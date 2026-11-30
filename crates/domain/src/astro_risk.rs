//! Astro 全局交易设置的持久化值对象。
//!
//! 管理入口提交总持仓成本上限、全局风险阈值及强平补偿开关；Engine 使用内存副本。
//! 本模块只校验金额与百分比，不读取仓位、不执行补偿或连接外部存储。

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AstroGlobalSettings {
    #[serde(with = "rust_decimal::serde::str")]
    pub max_hold: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub mmr_forbid_open: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub mmr_force_reduce: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub liq_forbid_open: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub liq_force_reduce: Decimal,
    pub adl_liq_clean: bool,
}

impl Default for AstroGlobalSettings {
    fn default() -> Self {
        Self {
            max_hold: Decimal::ZERO,
            mmr_forbid_open: Decimal::ZERO,
            mmr_force_reduce: Decimal::ZERO,
            liq_forbid_open: Decimal::ZERO,
            liq_force_reduce: Decimal::ZERO,
            adl_liq_clean: true,
        }
    }
}

impl AstroGlobalSettings {
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.max_hold >= Decimal::ZERO
            && self
                .execution(crate::HedgingExecutionSettings::default())
                .is_valid()
    }

    #[must_use]
    pub fn execution(
        self,
        mut execution: crate::HedgingExecutionSettings,
    ) -> crate::HedgingExecutionSettings {
        execution.mmr_forbid_open = self.mmr_forbid_open;
        execution.mmr_force_reduce = self.mmr_force_reduce;
        execution.liq_forbid_open = self.liq_forbid_open;
        execution.liq_force_reduce = self.liq_force_reduce;
        execution
    }
}
