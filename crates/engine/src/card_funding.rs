//! Card 整点估算资金费的仓位选择与金额计算。
//!
//! 输入卡片定义、分账仓位及公开历史费率/标记价，输出有方向的整点快照与单卡估算利润。
//! 暂停卡片仍纳入；现货和交割腿不估算，真实资金费账单、网络重试和持久化不属于本模块。

use crate::{MarketStore, StrategyPositions};
use arb_domain::{
    CardFundingCard, CardFundingLeg, CardFundingSnapshot, CardProfit, CardProfitKind,
    EpisodeLeg, FundingRateQuote, HedgingRecord, InstrumentKind, PairMarketKind, market_pair,
};
use rust_decimal::Decimal;

pub async fn card_funding_snapshot(
    records: &[HedgingRecord],
    positions: &StrategyPositions,
    markets: &MarketStore,
    timestamp_ns: i64,
) -> CardFundingSnapshot {
    let mut cards = Vec::new();
    for record in records {
        if record.execution.card_options.transfer.is_some() {
            continue;
        }
        let h = &record.state.hedging;
        let mut legs = Vec::new();
        for (leg, side, sign) in [
            (&h.long, EpisodeLeg::Long, -Decimal::ONE),
            (&h.short, EpisodeLeg::Short, Decimal::ONE),
        ] {
            if PairMarketKind::from_market_type(leg.market_type) != PairMarketKind::Contract {
                continue;
            }
            if markets
                .instrument(&market_pair(leg.venue, leg.market_type, &leg.instrument))
                .await
                .is_some_and(|metadata| metadata.instrument_kind == InstrumentKind::Delivery)
            {
                continue;
            }
            let quantity = positions.position(&h.id, leg, side).await.quantity;
            if quantity > Decimal::ZERO {
                legs.push(CardFundingLeg {
                    leg: leg.clone(),
                    signed_quantity: sign * quantity,
                });
            }
        }
        if legs.is_empty() {
            continue;
        }
        let kind = match CardProfitKind::from_legs(&h.long, &h.short, Some(&h.strategy)) {
            CardProfitKind::SF | CardProfitKind::SR => CardProfitKind::FUNDING_SF_SR,
            CardProfitKind::FS => CardProfitKind::FUNDING_FS,
            _ => CardProfitKind::FUNDING_OTHER,
        };
        cards.push(CardFundingCard {
            hedging: h.id.clone(),
            kind,
            legs,
        });
    }
    CardFundingSnapshot {
        timestamp_ns,
        cards,
    }
}

#[must_use]
pub fn card_funding_profit(
    card: &CardFundingCard,
    timestamp_ns: i64,
    quotes: &[Option<FundingRateQuote>],
) -> Option<CardProfit> {
    let mut details = Vec::new();
    let mut amount = Decimal::ZERO;
    for (leg, quote) in card.legs.iter().zip(quotes) {
        if let Some(quote) = quote.filter(|quote| quote.is_valid_for(timestamp_ns)) {
            let fee = quote.rate * quote.mark_price * leg.signed_quantity;
            amount += fee;
            details.push(format!(
                "{} {}: {} × {} × {} = {}",
                leg.leg.venue.as_str(),
                leg.leg.instrument,
                quote.rate,
                quote.mark_price,
                leg.signed_quantity,
                fee
            ));
        }
    }
    if details.is_empty() {
        return None;
    }
    Some(CardProfit {
        id: format!("funding:{}:{}", timestamp_ns, card.hedging),
        hedging: card.hedging.clone(),
        amount,
        remark: format!("整点估算资金费；{}", details.join("；")),
        created_at_ms: timestamp_ns / 1_000_000,
        kind: card.kind,
        start_ts_ms: None,
        manual: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{HedgingLeg, MarketType, Venue};

    #[test]
    fn estimates_directional_native_units_and_distinguishes_missing_from_zero() {
        let leg = HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "test".into(),
        };
        let card = CardFundingCard {
            hedging: "card".into(),
            kind: CardProfitKind::FUNDING_OTHER,
            legs: vec![
                CardFundingLeg {
                    leg: leg.clone(),
                    signed_quantity: Decimal::from(-2),
                },
                CardFundingLeg {
                    leg,
                    signed_quantity: Decimal::from(3),
                },
            ],
        };
        let quote = FundingRateQuote {
            rate: Decimal::new(1, 2),
            mark_price: Decimal::from(100),
            timestamp_ns: 1,
        };
        assert_eq!(
            card_funding_profit(&card, 1, &[Some(quote), Some(quote)])
                .unwrap()
                .amount,
            Decimal::ONE
        );
        assert!(card_funding_profit(&card, 1, &[None, None]).is_none());
        let zero = FundingRateQuote {
            rate: Decimal::ZERO,
            ..quote
        };
        assert_eq!(
            card_funding_profit(&card, 1, &[Some(zero), None])
                .unwrap()
                .amount,
            Decimal::ZERO
        );
        assert!(
            card_funding_profit(&card, 600_000_000_001, &[Some(quote), Some(quote)]).is_none()
        );
    }
}
