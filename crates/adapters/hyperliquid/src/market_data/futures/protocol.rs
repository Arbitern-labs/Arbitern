//! 将永续 meta 的保证金表转换成统一名义价值档位；输入已选 coin 的元数据，输出可缓存的规则。
//! 只解释交易所档位与最大允许杠杆，不使用用户设置杠杆，不负责网络和账户风险决策。

use arb_domain::{MaintenanceMarginTier, MaintenanceMarginTiers};
use rust_decimal::Decimal;
use serde_json::Value;

pub(crate) fn maintenance_tiers(
    meta: &Value,
    coin: &Value,
    time: i64,
) -> Option<MaintenanceMarginTiers> {
    let table_id = coin
        .get("marginTableId")
        .and_then(Value::as_u64)
        .or_else(|| coin.get("maxLeverage").and_then(Value::as_u64))?;
    let table = meta
        .get("marginTables")?
        .as_array()?
        .iter()
        .find_map(|entry| {
            let entry = entry.as_array()?;
            (entry.first()?.as_u64()? == table_id)
                .then(|| entry.get(1))
                .flatten()
        })?;
    let rows = table.get("marginTiers")?.as_array()?;
    // Older fixed-leverage metadata omits marginTableId. Accept only its explicit single tier.
    if rows.is_empty() || (coin.get("marginTableId").is_none() && rows.len() != 1) {
        return None;
    }
    let mut tiers = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let floor: Decimal = row.get("lowerBound")?.as_str()?.parse().ok()?;
        let leverage = Decimal::from(row.get("maxLeverage")?.as_u64()?);
        if floor < Decimal::ZERO
            || leverage <= Decimal::ZERO
            || (index == 0 && !floor.is_zero())
            || tiers
                .last()
                .is_some_and(|tier: &MaintenanceMarginTier| tier.notional_floor >= Some(floor))
        {
            return None;
        }
        tiers.push(MaintenanceMarginTier {
            id: u64::try_from(index).ok()?.checked_add(1)?,
            notional_floor: Some(floor),
            maintenance_margin_rate: Decimal::ONE
                .checked_div(leverage.checked_mul(Decimal::TWO)?)?,
        });
    }
    Some(MaintenanceMarginTiers {
        tiers,
        observed_at_ns: time,
        source: "Hyperliquid meta.marginTables: 1 / (2 * tier.maxLeverage)".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_table_not_user_leverage_defines_rates_and_floors() {
        let meta = json!({"marginTables":[[51,{"marginTiers":[
            {"lowerBound":"0","maxLeverage":10},
            {"lowerBound":"3000000","maxLeverage":5}
        ]}]]});
        let coin = json!({"name":"xyz:TEST","maxLeverage":10,"marginTableId":51});
        let rules = maintenance_tiers(&meta, &coin, 123).unwrap();
        assert_eq!(rules.tiers[0].maintenance_margin_rate, Decimal::new(5, 2));
        assert_eq!(rules.tiers[1].maintenance_margin_rate, Decimal::new(1, 1));
        assert_eq!(
            rules.tiers[1].notional_floor,
            Some(Decimal::from(3_000_000))
        );
        assert_eq!(rules.observed_at_ns, 123);
        assert!(maintenance_tiers(&meta, &json!({"marginTableId":999}), 123).is_none());
        assert!(maintenance_tiers(&meta, &json!({"maxLeverage":51}), 123).is_none());
    }
}
