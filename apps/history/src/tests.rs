//! 離線比對 Core 與插件的 HTTP 歷史合同。替身只提供未整理的行情資料，兩端均執行實際 handler。

use super::*;
use arb_domain::{
    HistoricalRatePoint, InstrumentMetadata, KlinePoint, MarketType, PairCatalogEntry, Venue,
};
use arb_engine_core::PairCatalogStore;
use arb_ports::{MinuteCandlesUnsupported, RateHistoryKind, RateHistoryUnsupported};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, header},
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use tower::ServiceExt;
use url::Url;

const SYMBOL: &str = "okx:swap:BTC-USDT-SWAP";
const MINUTE: i64 = 60_000;
const BASE: i64 = 6 * 60 * MINUTE;
const TOKEN: &str = "fixture-history-bearer-only-for-offline-tests";

fn listing() -> [PairCatalogEntry; 2] {
    [
        PairCatalogEntry::new(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "BTC", "USDT"),
        PairCatalogEntry::new(Venue::Okx, MarketType::Swap, "ETH-USDT-SWAP", "ETH", "USDT"),
    ]
}

struct MarketFixture;

#[async_trait::async_trait]
impl ControlMarketQuery for MarketFixture {
    async fn fetch_rest_snapshot(&self, _: &Subscription) -> Result<(InstrumentMetadata, Decimal)> {
        unreachable!()
    }

    async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from: i64,
        to: i64,
    ) -> Result<Vec<KlinePoint>> {
        if subscription.instrument == "ETH-USDT-SWAP" {
            return Err(MinuteCandlesUnsupported.into());
        }
        assert_eq!(subscription.instrument, "BTC-USDT-SWAP");
        Ok([11, 1, 3, 1, 10, 0, 6]
            .into_iter()
            .map(|minute| {
                let open_time = (BASE + minute * MINUTE) * 1_000_000;
                let price = Decimal::from(minute + 1);
                KlinePoint {
                    open_time,
                    close_time: open_time + MINUTE * 1_000_000 - 1,
                    open: price,
                    high: price,
                    low: price,
                    close: price,
                    base_volume: Decimal::ONE,
                    quote_volume: price,
                    trade_count: None,
                }
            })
            .filter(|point| (from..to).contains(&point.open_time))
            .collect())
    }

    async fn fetch_rate_history(
        &self,
        subscription: &Subscription,
        kind: RateHistoryKind,
        _: i64,
        _: i64,
    ) -> Result<Vec<HistoricalRatePoint>> {
        if subscription.instrument == "ETH-USDT-SWAP" {
            return Err(RateHistoryUnsupported(kind).into());
        }
        let sign = match kind {
            RateHistoryKind::PremiumIndex => 1,
            RateHistoryKind::SettledFunding => -1,
        };
        Ok([11, 1, 1, 6, 12, -1]
            .into_iter()
            .map(|minute| HistoricalRatePoint {
                time: (BASE + minute * MINUTE) * 1_000_000,
                value: Decimal::new(sign * minute, 4),
            })
            .collect())
    }
}

async fn get_json(router: &Router, path: &str) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn catalog_fixture() -> (Catalog, tokio::task::JoinHandle<()>) {
    let catalog = Router::new().route(
        "/api/core/v1/catalog",
        get(|headers: HeaderMap| async move {
            assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {TOKEN}"));
            let entries = listing()
                .into_iter()
                .map(|entry| {
                    let mut value = serde_json::to_value(&entry).unwrap();
                    value["symbol"] = json!(entry.identity());
                    value
                })
                .collect::<Vec<_>>();
            Json(json!({"version": 1, "total": 2, "items": entries, "cursor": null}))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, catalog).await.unwrap() });
    (Catalog::new(&origin, TOKEN.into()).unwrap(), task)
}

#[tokio::test]
async fn public_history_http_parity_with_core() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let store = Arc::new(PairCatalogStore::new());
    store.seed(listing()).await;
    let core = arb_control_api::test_control_router::history_router(store, Arc::new(MarketFixture));
    let (catalog, task) = catalog_fixture().await;
    let plugin = history_routes().with_state(Arc::new(App {
        catalog,
        history: HistoryService::default(),
        reads: tokio::sync::Semaphore::new(1),
        source: |_| Box::new(MarketFixture),
    }));
    let to = BASE + 12 * MINUTE;
    for (endpoint, variant, key, expected) in [
        (
            "minute-candles",
            "interval=1m",
            "candles",
            vec![0, 1, 3, 6, 10, 11],
        ),
        ("minute-candles", "interval=5m", "candles", vec![0, 5, 10]),
        ("rate-history", "kind=premium", "points", vec![1, 6, 11]),
        ("rate-history", "kind=funding", "points", vec![1, 6, 11]),
    ] {
        let path = format!("/api/v1/markets/{endpoint}?from={BASE}&to={to}&{variant}");
        let (status, data) = get_json(&plugin, &format!("{path}&symbol={SYMBOL}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (status, data.clone()),
            get_json(
                &core,
                &format!("{path}&market=okx-futures&pair=BTC-USDT-SWAP")
            )
            .await
        );
        let timestamps = data[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (row["timestamp"].as_i64().unwrap() - BASE) / MINUTE)
            .collect::<Vec<_>>();
        assert_eq!(timestamps, expected);
        match variant {
            "interval=5m" => {
                assert_eq!(data["last_minute"], BASE + 11 * MINUTE);
                assert_eq!(data["candles"][2]["close"], "12");
                assert_eq!(data["candles"][2]["volume"], "23");
            }
            "kind=premium" => assert_eq!(data["points"][0]["value"], "0.0001"),
            "kind=funding" => assert_eq!(data["points"][0]["value"], "-0.0001"),
            _ => {}
        }
    }
    for (endpoint, variant, expected_core) in [
        (
            "minute-candles",
            "interval=1m",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            "minute-candles",
            "interval=5m",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        ("rate-history", "kind=funding", StatusCode::NOT_IMPLEMENTED),
    ] {
        let path = format!("/api/v1/markets/{endpoint}?from={BASE}&to={to}&{variant}");
        assert_eq!(
            get_json(&plugin, &format!("{path}&symbol=okx:swap:ETH-USDT-SWAP"))
                .await
                .0,
            StatusCode::NOT_IMPLEMENTED
        );
        assert_eq!(
            get_json(
                &core,
                &format!("{path}&market=okx-futures&pair=ETH-USDT-SWAP")
            )
            .await
            .0,
            expected_core
        );
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}
