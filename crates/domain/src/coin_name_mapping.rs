//! 交易所原生 instrument 与统一币名之间的控制面映射。
//!
//! 本模块输入已归一化的交易所、产品类型和名称，输出可持久化的映射值对象；交易所目录查询、
//! 映射查找编排、价格/数量换算和数据库读写不属于本模块。

use crate::{PairMarketKind, Venue};
use serde::{Deserialize, Serialize};

/// A venue-scoped mapping from an exchange-native instrument to a shared coin name.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct CoinNameMapping {
    pub id: String,
    pub venue: Venue,
    pub kind: PairMarketKind,
    pub original_name: String,
    pub unified_name: String,
}

impl CoinNameMapping {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_identity(&self.id)
            && matches!(self.kind, PairMarketKind::Spot | PairMarketKind::Contract)
            && valid_native_name(&self.original_name)
            && valid_unified_name(&self.unified_name)
    }
}

fn valid_identity(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= 128
        && !value.chars().any(char::is_control)
}

fn valid_native_name(value: &str) -> bool {
    valid_identity(value) && !value.chars().any(char::is_whitespace)
}

fn valid_unified_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.bytes().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b':' | b'.')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping() -> CoinNameMapping {
        CoinNameMapping {
            id: "skhynix-hyper".into(),
            venue: Venue::Hyperliquid,
            kind: PairMarketKind::Contract,
            original_name: "SKHX".into(),
            unified_name: "SKHYNIX".into(),
        }
    }

    #[test]
    fn validates_mapping_names_and_scope() {
        assert!(mapping().is_valid());

        let mut invalid = mapping();
        invalid.kind = PairMarketKind::Margin;
        assert!(!invalid.is_valid());

        invalid = mapping();
        invalid.original_name = " SKHX".into();
        assert!(!invalid.is_valid());

        invalid = mapping();
        invalid.unified_name = "skhynix".into();
        assert!(!invalid.is_valid());

        invalid.unified_name = "A-B".into();
        assert!(!invalid.is_valid());
    }
}
