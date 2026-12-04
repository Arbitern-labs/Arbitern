//! 進程級交易設定，由應用在啓動和時鐘校準時更新，供 Tick 即時讀取。
//!
//! 兩項設定各自以原子值共享，生命週期獨立於卡片和 Worker。

use std::sync::atomic::{AtomicBool, AtomicI64};

#[derive(Default)]
pub struct RuntimeSettings {
    pub clock_offset_ms: AtomicI64,
    pub hl_close_allow_reverse_position: AtomicBool,
}
