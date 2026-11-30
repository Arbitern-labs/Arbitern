//! Gate 目录发现功能目录，按标准 Gate 与 `CrossEx` 来源组织交易对目录适配器。
//! 子模块把外部目录响应转换为统一条目；实时行情、账户和订单生命周期不属于此处。

pub(crate) mod cross_ex;
pub(crate) mod gate;
