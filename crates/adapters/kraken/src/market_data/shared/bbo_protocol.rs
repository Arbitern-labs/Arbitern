//! 编解码 Kraken Spot v2 与 Futures v1 公共 ticker 的订阅、确认和完整 BBO。
//! 每个产品独占协议实例；Spot 通过所属 Source 的 `AssetPairs` 缓存映射 WS 名称到原生 instrument。
//! 输出精确 Decimal 价量同帧；连接、重连、队列与取消由共享 WS 运行时负责，账户和下单不在此处。

use crate::market_data::spot::KrakenSpotSource;
use adapter_polling::{
    PublicDataError, SourceError,
    public_ws::{BboProtocol, bbo_frame},
};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{MarketFrame, MarketType, Venue};
use async_trait::async_trait;
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{collections::HashMap, str::FromStr, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(crate) struct KrakenBboProtocol<'a> {
    spot: Option<&'a KrakenSpotSource>,
    client: Client,
    instruments_by_symbol: HashMap<String, String>,
}

impl<'a> KrakenBboProtocol<'a> {
    pub(crate) fn new(spot: Option<&'a KrakenSpotSource>) -> Result<Self, SourceError> {
        Ok(Self {
            spot,
            client: Client::builder().timeout(Duration::from_secs(8)).build()?,
            instruments_by_symbol: HashMap::new(),
        })
    }
}

#[async_trait]
impl BboProtocol for KrakenBboProtocol<'_> {
    fn url(&self) -> &str {
        if self.spot.is_some() {
            "wss://ws.kraken.com/v2"
        } else {
            "wss://futures.kraken.com/ws/v1"
        }
    }

    async fn subscription_messages(
        &mut self,
        instruments: &[String],
        subscribe: bool,
    ) -> Result<Vec<String>, SourceError> {
        let operation = if subscribe {
            "subscribe"
        } else {
            "unsubscribe"
        };
        if let Some(source) = self.spot {
            if subscribe {
                let symbols = source.ws_symbols(&self.client).await?;
                for instrument in instruments {
                    let symbol = symbols
                        .get(instrument)
                        .ok_or_else(|| format!("Kraken WS symbol unavailable for {instrument}"))?;
                    self.instruments_by_symbol
                        .insert(symbol.clone(), instrument.clone());
                }
            }
            let mut symbols = self
                .instruments_by_symbol
                .iter()
                .filter(|(_, instrument)| instruments.contains(instrument))
                .map(|(symbol, _)| symbol.clone())
                .collect::<Vec<_>>();
            symbols.sort_unstable();
            if !subscribe {
                self.instruments_by_symbol
                    .retain(|_, instrument| !instruments.contains(instrument));
            }
            Ok(symbols
                .chunks(50)
                .map(|symbols| {
                    json!({"method":operation,"params":{
                "channel":"ticker","symbol":symbols,"event_trigger":"bbo"}})
                    .to_string()
                })
                .collect())
        } else {
            if instruments
                .iter()
                .any(|instrument| !instrument.starts_with("PF_"))
            {
                return Err("Kraken BBO only supports linear PF_ futures".into());
            }
            Ok(instruments
                .chunks(50)
                .map(|symbols| {
                    json!({"event":operation,"feed":"ticker","product_ids":symbols}).to_string()
                })
                .collect())
        }
    }

    fn heartbeat(&self) -> String {
        if self.spot.is_some() {
            r#"{"method":"ping"}"#.into()
        } else {
            r#"{"event":"ping"}"#.into()
        }
    }

    fn reset(&mut self) {
        self.instruments_by_symbol.clear();
    }

    fn parse(
        &mut self,
        text: &str,
        received: i64,
    ) -> Result<Vec<(String, MarketFrame)>, SourceError> {
        let root: Value = serde_json::from_str(text)?;
        if root["success"] == false
            || matches!(
                root["event"].as_str(),
                Some("error" | "subscribed_failed" | "unsubscribed_failed")
            )
        {
            return Err(format!(
                "Kraken public WS rejected: {}",
                root.get("error")
                    .or_else(|| root.get("message"))
                    .unwrap_or(&Value::Null)
            )
            .into());
        }
        let mut frames = Vec::new();
        if self.spot.is_some() {
            if root["channel"] != "ticker" {
                return Ok(frames);
            }
            let rows = required_field(&root, "data")
                .and_then(|value| value.as_array().ok_or(DataParseError::unparseable("data")))
                .map_err(|error| public_error(None, error))?;
            for item in rows {
                let symbol =
                    required_text(item, "symbol").map_err(|error| public_error(None, error))?;
                let Some(instrument) = self.instruments_by_symbol.get(symbol) else {
                    continue;
                };
                let timestamp = required_text(item, "timestamp")
                    .and_then(|raw| {
                        OffsetDateTime::parse(raw, &Rfc3339)
                            .map_err(|_| DataParseError::unparseable("timestamp"))
                    })
                    .and_then(|timestamp| {
                        i64::try_from(timestamp.unix_timestamp_nanos())
                            .map_err(|_| DataParseError::implausible("timestamp"))
                    })
                    .map_err(|error| public_error(Some(instrument), error))?;
                let frame = parse_frame(
                    item,
                    MarketType::Spot,
                    instrument,
                    timestamp,
                    received,
                    ["bid_qty", "ask_qty"],
                )?;
                frames.push((instrument.clone(), frame));
            }
        } else {
            if root["feed"] != "ticker" || root.get("event").is_some() {
                return Ok(frames);
            }
            if root["suspended"] == true {
                return Ok(frames);
            }
            let instrument =
                required_text(&root, "product_id").map_err(|error| public_error(None, error))?;
            if !instrument.starts_with("PF_") {
                return Err("unexpected Kraken futures product".into());
            }
            // PF_ ticker sizes are base quantities, matching the REST ticker boundary.
            let timestamp = required_field(&root, "time")
                .and_then(|raw| raw.as_i64().ok_or(DataParseError::unparseable("time")))
                .and_then(|time| {
                    time.checked_mul(1_000_000)
                        .ok_or(DataParseError::implausible("time"))
                })
                .map_err(|error| public_error(Some(instrument), error))?;
            let frame = parse_frame(
                &root,
                MarketType::Futures,
                instrument,
                timestamp,
                received,
                ["bid_size", "ask_size"],
            )?;
            frames.push((instrument.into(), frame));
        }
        Ok(frames)
    }
}

fn public_error(symbol: Option<&str>, error: DataParseError) -> SourceError {
    PublicDataError {
        symbol: symbol.map(str::to_owned),
        error,
    }
    .into()
}

fn required_field<'a>(item: &'a Value, field: &'static str) -> Result<&'a Value, DataParseError> {
    item.get(field).ok_or(DataParseError::missing(field))
}

fn required_text<'a>(item: &'a Value, field: &'static str) -> Result<&'a str, DataParseError> {
    required_field(item, field)?
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or(DataParseError::unparseable(field))
}

fn parse_frame(
    item: &Value,
    market: MarketType,
    instrument: &str,
    timestamp: i64,
    received: i64,
    [bid_size, ask_size]: [&'static str; 2],
) -> Result<MarketFrame, SourceError> {
    let value = |field| number(item, field).map_err(|error| public_error(Some(instrument), error));
    bbo_frame(
        Venue::Kraken,
        market,
        instrument,
        None,
        timestamp,
        received,
        [
            value("bid")?,
            value(bid_size)?,
            value("ask")?,
            value(ask_size)?,
        ],
    )
    .map_err(|_| public_error(Some(instrument), DataParseError::implausible("bbo")))
}

fn number(item: &Value, field: &'static str) -> Result<Decimal, DataParseError> {
    // serde_json's arbitrary_precision feature preserves the original JSON number lexeme.
    let value = required_field(item, field)?;
    let raw = match value {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => return Err(DataParseError::unparseable(field)),
    };
    Decimal::from_str(&raw)
        .or_else(|_| Decimal::from_scientific(&raw))
        .map_err(|_| DataParseError::unparseable(field))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bbo_parse_problems_carry_the_product_symbol_and_field() {
        let mut protocol = KrakenBboProtocol::new(None).unwrap();
        let error = protocol.parse(
            r#"{"feed":"ticker","product_id":"PF_XBTUSD","time":1700000000123,"bid":"bad","ask":101,"bid_size":1,"ask_size":2}"#,
            1_700_000_000_124_000_000,
        ).unwrap_err();
        let error = error.downcast_ref::<PublicDataError>().unwrap();
        assert_eq!(error.symbol.as_deref(), Some("PF_XBTUSD"));
        assert_eq!(error.error, DataParseError::unparseable("bid"));
    }

    use arb_domain::{TickType, market_pair_id};

    #[tokio::test]
    #[ignore = "requires public Kraken WS/REST access; does not use accounts or orders"]
    async fn public_bbo_smoke() {
        use crate::market_data::futures::KrakenFuturesSource;
        use adapter_polling::{LifecycleReporter, PublicMarketSource};
        use arb_domain::{MarketChannel, Subscription};
        use std::collections::HashSet;
        use tokio::sync::{mpsc, watch};
        use tokio_util::sync::CancellationToken;

        let sources: [(Box<dyn PublicMarketSource>, &str); 2] = [
            (Box::new(KrakenSpotSource::default()), "XBTUSD"),
            (Box::new(KrakenFuturesSource), "PF_XBTUSD"),
        ];
        let (status, _) = mpsc::channel(1);
        let _adapter = crate::new_spot_market_data_adapter(status);
        for (source, instrument) in sources {
            let market = source.market_type();
            let (desired_tx, desired_rx) = watch::channel(HashSet::from([Subscription {
                venue: Venue::Kraken,
                market_type: market,
                instrument: instrument.into(),
                channel: MarketChannel::BestBidAsk,
            }]));
            let (market_tx, mut market_rx) = mpsc::channel(4);
            let (status_tx, mut status_rx) = mpsc::channel(32);
            let reporter = LifecycleReporter::new(Venue::Kraken, market, status_tx);
            let shutdown = CancellationToken::new();
            let token = shutdown.clone();
            let stream =
                tokio::spawn(
                    async move { source.stream(desired_rx, market_tx, reporter, token).await },
                );
            let frame = tokio::time::timeout(Duration::from_secs(25), market_rx.recv()).await;
            shutdown.cancel();
            tokio::time::timeout(Duration::from_secs(2), stream)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            while let Ok(status) = status_rx.try_recv() {
                eprintln!("{:?}", status.state);
            }
            let frame = frame
                .expect("Kraken WS BBO timed out")
                .expect("Kraken WS producer stopped");
            assert_eq!(
                frame.pair_id,
                market_pair_id(Venue::Kraken, market, instrument)
            );
            assert_eq!(frame.values().len(), 4);
            assert!(
                frame
                    .values()
                    .iter()
                    .all(|value| value.value() > Decimal::ZERO)
            );
            eprintln!("Kraken {market:?} {instrument}: WS BBO received");
            drop(desired_tx);
        }
    }

    #[tokio::test]
    async fn subscriptions_errors_and_exact_bbo_cover_both_products() {
        let (status, _) = tokio::sync::mpsc::channel(1);
        let _adapter = crate::new_spot_market_data_adapter(status);
        let mut futures = KrakenBboProtocol::new(None).unwrap();
        let messages = futures
            .subscription_messages(&["PF_XBTUSD".into()], true)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&messages[0]).unwrap(),
            json!({"event":"subscribe","feed":"ticker","product_ids":["PF_XBTUSD"]})
        );
        assert!(
            futures
                .subscription_messages(&["PI_XBTUSD".into()], true)
                .await
                .is_err()
        );
        assert!(
            futures
                .parse(r#"{"event":"subscribed","feed":"ticker"}"#, 1)
                .unwrap()
                .is_empty()
        );
        assert!(
            futures
                .parse(r#"{"event":"subscribed_failed","feed":"ticker"}"#, 1)
                .is_err()
        );
        let rows = futures.parse(r#"{"feed":"ticker","product_id":"PF_XBTUSD","time":1700000000123,
            "bid":100.0000000000000000001,"ask":101.0000000000000000001,"bid_size":0.123456789123456789,"ask_size":2}"#,
            1_700_000_000_124_000_000).unwrap();
        let frame = rows[0].1;
        assert_eq!(
            frame.pair_id,
            market_pair_id(Venue::Kraken, MarketType::Futures, "PF_XBTUSD")
        );
        assert_eq!(frame.time_ns, 1_700_000_000_123_000_000);
        assert_eq!(
            frame.values()[0].value().to_string(),
            "100.0000000000000000001"
        );
        assert_eq!(
            frame.values()[1].value().to_string(),
            "0.123456789123456789"
        );
        assert_eq!(frame.values().len(), 4);
        let source = KrakenSpotSource::default();
        let mut spot = KrakenBboProtocol::new(Some(&source)).unwrap();
        spot.instruments_by_symbol
            .insert("BTC/USD".into(), "XBTUSD".into());
        assert!(
            spot.parse(r#"{"method":"subscribe","success":true}"#, 1)
                .unwrap()
                .is_empty()
        );
        assert!(
            spot.parse(
                r#"{"method":"subscribe","success":false,"error":"unsupported pair"}"#,
                1
            )
            .is_err()
        );
        let rows = spot.parse(r#"{"channel":"ticker","type":"snapshot","data":[{"symbol":"BTC/USD","bid":100,"bid_qty":0.123456789123456789,"ask":101,"ask_qty":2,"timestamp":"2023-11-14T22:13:20.123456Z"}]}"#,
            1_700_000_000_124_000_000).unwrap();
        assert_eq!(rows[0].0, "XBTUSD");
        assert_eq!(
            rows[0].1.pair_id,
            market_pair_id(Venue::Kraken, MarketType::Spot, "XBTUSD")
        );
        assert_eq!(rows[0].1.time_ns, 1_700_000_000_123_456_000);
        assert_eq!(rows[0].1.values()[3].kind, TickType::AskSize);
        let removed = spot
            .subscription_messages(&["XBTUSD".into()], false)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&removed[0]).unwrap(),
            json!({"method":"unsubscribe","params":{"channel":"ticker","symbol":["BTC/USD"],"event_trigger":"bbo"}})
        );
        assert!(spot.instruments_by_symbol.is_empty());
        for invalid in [
            r#"{"feed":"ticker","product_id":"PF_XBTUSD","time":1700000000123,"bid":100,"ask":101,"bid_size":-1,"ask_size":2}"#,
            r#"{"feed":"ticker","product_id":"PF_XBTUSD","time":1700000000123,"bid":100,"ask":101,"bid_size":1}"#,
        ] {
            assert!(futures.parse(invalid, 1_700_000_000_124_000_000).is_err());
        }
    }
}
