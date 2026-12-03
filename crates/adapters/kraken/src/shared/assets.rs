//! 将 Kraken 的历史资产代码映射为目录、行情元数据和账户事实共用的资产身份。
//! 输入交易所公开或私有响应中的资产代码，输出稳定的领域资产名；原生交易对 instrument 始终由调用方保留。
//! 本模块不解析交易对、不处理金额，也不负责账户或行情生命周期。

/// Maps Kraken's legacy asset aliases to the canonical asset names used by the domain model.
pub(crate) fn normalize_asset(value: &str) -> String {
    let value = value.strip_suffix(".T").unwrap_or(value);
    match value {
        "XXBT" | "XBT" => "BTC",
        "XXDG" | "XDG" => "DOGE",
        "XXRP" => "XRP",
        "XETH" => "ETH",
        "XETC" => "ETC",
        "XMLN" => "MLN",
        "XLTC" => "LTC",
        "XXLM" => "XLM",
        "XXMR" => "XMR",
        "XZEC" => "ZEC",
        "XREP" => "REP",
        "ZUSD" => "USD",
        "ZEUR" => "EUR",
        "ZGBP" => "GBP",
        "ZCAD" => "CAD",
        "ZJPY" => "JPY",
        "ZCHF" => "CHF",
        "ZAUD" => "AUD",
        "ZARS" => "ARS",
        "ZCLP" => "CLP",
        "ZCOP" => "COP",
        "ZDKK" => "DKK",
        "ZGEL" => "GEL",
        "ZGHS" => "GHS",
        "ZLKR" => "LKR",
        "ZMXN" => "MXN",
        "ZPLN" => "PLN",
        "ZSEK" => "SEK",
        "ZUGX" => "UGX",
        "ZVND" => "VND",
        "ZXOF" => "XOF",
        value => value,
    }
    .to_owned()
}

/// The native futures product supports linear perpetuals.
pub(crate) fn is_supported_future(instrument: &str) -> bool {
    instrument.starts_with("PF_")
}

#[cfg(test)]
mod tests {
    use super::normalize_asset;

    #[test]
    fn normalizes_legacy_aliases_without_rewriting_modern_assets() {
        for (raw, canonical) in [
            ("XXBT", "BTC"),
            ("XBT", "BTC"),
            ("XXRP", "XRP"),
            ("XETH", "ETH"),
            ("XETC", "ETC"),
            ("XMLN", "MLN"),
            ("ZARS", "ARS"),
            ("XXDG", "DOGE"),
            ("XDG", "DOGE"),
            ("ZUSD", "USD"),
            ("ZEUR", "EUR"),
            ("XAUT", "XAUT"),
            ("ZETA", "ZETA"),
        ] {
            assert_eq!(normalize_asset(raw), canonical, "asset alias {raw}");
        }
    }
}
