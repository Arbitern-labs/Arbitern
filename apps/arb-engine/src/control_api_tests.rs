//! 控制面协议、账户发现、投影和动态监控的回归测试。
//!
//! 将脱敏请求和临时状态送入父模块边界，以断言验证协议及状态结果；
//! 不连接真实交易所，也不承担生产运行时装配或实盘验收。

use super::account_discovery::{
    binance_markets_from_diagnostics, binance_permission_summary, bybit_markets_from_diagnostics,
    gate_markets_from_diagnostics, okx_markets_from_diagnostics,
    retry_account_transport_with_delays, transport_failure_reason,
    validate_supported_account_route,
};
use super::*;

use arb_domain::{KlineSeries, MarketFrame, PairId, TradingMode};
use arb_engine_core::{
    FreshBboSnapshot, FreshPairBboSnapshot, MarketStore, PairBboSnapshotError,
    PairStrategyEvaluation, PairStrategySpec, PairTradeDirection,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::sync::atomic::AtomicUsize;

struct TestPipelineControl {
    routes: HashSet<(Venue, MarketType)>,
}

#[tokio::test]
async fn execution_latency_without_orders_has_no_fabricated_samples() {
    let registry = AccountExecutionRegistry::default();
    let response = serde_json::to_value(order_latency_snapshot(&registry).await.unwrap()).unwrap();
    assert_eq!(response["source"], "order_request");
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 8);
    for item in items {
        assert_eq!(item["status"], "no_sample");
        assert!(item["rtt_ms"].is_null());
        assert!(item["measured_at"].is_null());
        assert!(item["market_type"].is_null());
        assert!(item.get("host").is_none());
    }
}

#[async_trait::async_trait]
impl crate::subscription_registry::MarketPipelineControl for TestPipelineControl {
    fn supports(&self, route: (Venue, MarketType)) -> bool {
        self.routes.contains(&route)
    }

    async fn reconcile(
        &self,
        _route: (Venue, MarketType),
        _desired: HashSet<arb_domain::Subscription>,
    ) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn store_debug_snapshot_projects_public_tick_state_with_catalog_identity() {
    let tick_store = TickStore::new();
    let market_store = MarketStore::new();
    let pair_catalog = PairCatalogStore::new();
    let pair = PairCatalogEntry::new(Venue::Binance, MarketType::Spot, "BTCUSDT", "BTC", "USDT");
    let pair_id = pair.pair_id();
    pair_catalog.seed([pair]).await;
    tick_store.reset(HashSet::from([pair_id])).await;
    market_store
        .reset(HashSet::from(["binance:spot:BTCUSDT".to_owned()]))
        .await;
    market_store
        .apply(ReferenceData::KlineSeries(KlineSeries {
            pair: "binance:spot:BTCUSDT".into(),
            interval: "1m".into(),
            interval_ns: 60_000_000_000,
            points: Vec::new(),
            time: 1_700_000_000_100_000_000,
            timeliness: 3_000_000,
            source: "test kline".into(),
        }))
        .await;
    tick_store
        .apply(
            MarketFrame::new(
                pair_id,
                Some(17),
                1_700_000_000_000_000_000,
                2_000_000,
                [
                    (TickType::BidPrice, Decimal::new(70_000, 0)),
                    (TickType::BidSize, Decimal::new(12, 1)),
                    (TickType::AskPrice, Decimal::new(70_001, 0)),
                    (TickType::AskSize, Decimal::new(8, 1)),
                ],
            )
            .unwrap(),
        )
        .await;

    let snapshot = build_store_debug_snapshot(&tick_store, &market_store, &pair_catalog)
        .await
        .unwrap();

    assert_eq!(snapshot.tick_store.market_count, 1);
    assert_eq!(snapshot.tick_store.value_count, 4);
    assert_eq!(
        snapshot.tick_store.markets[0].pair_id,
        pair_id.0.to_string()
    );
    assert_eq!(
        snapshot.tick_store.markets[0].pair.as_deref(),
        Some("binance:spot:BTCUSDT")
    );
    assert_eq!(
        snapshot.tick_store.markets[0].values[0].tick_type,
        TickType::AskPrice
    );
    assert_eq!(snapshot.tick_store.markets[0].values[0].value, "70001");
    assert_eq!(snapshot.market_store.entry_count, 1);
    assert_eq!(
        snapshot.market_store.entries[0].key,
        "kline:binance:spot:BTCUSDT:1m"
    );
    assert_eq!(
        snapshot.market_store.entries[0].time_ns,
        "1700000000100000000"
    );
    assert_eq!(
        snapshot.market_store.entries[0].data["kind"],
        "kline_series"
    );
    assert_eq!(
        snapshot.market_store.entries[0].data["time"],
        "1700000000100000000"
    );
}

fn formula_leg(account_id: Option<&str>) -> FormulaEvaluationLegRequest {
    FormulaEvaluationLegRequest {
        market: "binance-futures".into(),
        pair: "BTCUSDT".into(),
        account: account_id.map(str::to_owned),
    }
}

fn formula_request(
    long: Option<FormulaEvaluationLegRequest>,
    short: Option<FormulaEvaluationLegRequest>,
) -> FormulaEvaluationContextRequest {
    FormulaEvaluationContextRequest {
        long,
        short,
        scale: FormulaDecimalInput(serde_json::Number::from(1)),
        overrides: HashMap::new(),
    }
}

#[test]
fn formula_evaluation_validates_arbitern_leg_and_account_requirements() {
    let ticker = NumericFormula::parse("long.bid_price").unwrap().variables();
    let error =
        validate_formula_evaluation_legs(&ticker, std::iter::empty(), &formula_request(None, None))
            .unwrap_err();
    assert_eq!(error.code, "invalid_formula_evaluation");

    let overridden = HashSet::from([ticker[0]]);
    validate_formula_evaluation_legs(&ticker, overridden.iter(), &formula_request(None, None))
        .unwrap();

    let position = NumericFormula::parse("short.quantity").unwrap().variables();
    let error = validate_formula_evaluation_legs(
        &position,
        std::iter::empty(),
        &formula_request(None, Some(formula_leg(None))),
    )
    .unwrap_err();
    assert!(error.message.contains("short 腿账户"));
    validate_formula_evaluation_legs(
        &position,
        std::iter::empty(),
        &formula_request(None, Some(formula_leg(Some("main")))),
    )
    .unwrap();
}

#[test]
fn formula_evaluation_accepts_exactly_the_twenty_arbitern_market_ids() {
    let cases = [
        ("binance-futures", Venue::Binance, MarketType::UsdmFutures),
        ("binance-spot", Venue::Binance, MarketType::Spot),
        ("binance-stock", Venue::Binance, MarketType::Stock),
        ("bybit-futures", Venue::Bybit, MarketType::Futures),
        ("bybit-spot", Venue::Bybit, MarketType::Spot),
        ("bitget-futures", Venue::Bitget, MarketType::Futures),
        ("bitget-spot", Venue::Bitget, MarketType::Spot),
        ("gate-futures", Venue::Gate, MarketType::Futures),
        ("gate-spot", Venue::Gate, MarketType::Spot),
        ("gate-stock", Venue::Gate, MarketType::Stock),
        ("okx-futures", Venue::Okx, MarketType::Swap),
        ("okx-spot", Venue::Okx, MarketType::Spot),
        (
            "hyperliquid-futures",
            Venue::Hyperliquid,
            MarketType::Futures,
        ),
        ("hyperliquid-spot", Venue::Hyperliquid, MarketType::Spot),
        ("aster-futures", Venue::Aster, MarketType::Futures),
        ("aster-spot", Venue::Aster, MarketType::Spot),
        ("kraken-futures", Venue::Kraken, MarketType::Futures),
        ("kraken-spot", Venue::Kraken, MarketType::Spot),
        (
            "gate-crossex-futures",
            Venue::GateCrossEx,
            MarketType::Futures,
        ),
        ("gate-crossex-spot", Venue::GateCrossEx, MarketType::Spot),
    ];
    assert_eq!(cases.len(), 20);
    for (market, venue, market_type) in cases {
        assert_eq!(
            arbitern_formula_market_route(market).unwrap(),
            (venue, market_type)
        );
    }
    assert!(arbitern_formula_market_route("binance-coinm").is_err());
}

#[test]
fn arbitern_market_search_contract_defaults_to_twenty_and_rejects_unknown_or_out_of_range() {
    let query: ArbiternMarketSearchQuery = serde_json::from_value(json!({})).unwrap();
    assert_eq!(query.search, "");
    assert_eq!(query.limit().unwrap(), 20);
    let query: ArbiternMarketSearchQuery =
        serde_json::from_value(json!({"search":" btc ","limit":100})).unwrap();
    assert_eq!(query.search, " btc ");
    assert_eq!(query.limit().unwrap(), 100);
    let zero: ArbiternMarketSearchQuery = serde_json::from_value(json!({"limit":0})).unwrap();
    assert_eq!(zero.limit().unwrap_err().code, "invalid_market_query");
    let too_many: ArbiternMarketSearchQuery = serde_json::from_value(json!({"limit":101})).unwrap();
    assert_eq!(too_many.limit().unwrap_err().code, "invalid_market_query");
    assert!(
        serde_json::from_value::<ArbiternMarketSearchQuery>(json!({"cursor":"legacy"})).is_err()
    );
}

#[test]
fn arbitern_log_levels_only_expose_levels_enabled_by_the_minimum_filter() {
    assert_eq!(
        operator_levels_for_filter(None),
        vec![
            OperatorLogLevel::Fatal,
            OperatorLogLevel::Error,
            OperatorLogLevel::Warn,
            OperatorLogLevel::Info,
        ]
    );
    assert_eq!(
        operator_levels_for_filter(Some("warn,adapter_binance=debug")),
        ALL_OPERATOR_LOG_LEVELS[..=4]
    );
    assert!(operator_levels_for_filter(Some("off")).is_empty());
    assert_eq!(
        operator_levels_for_filter(Some("not-a-filter")),
        ALL_OPERATOR_LOG_LEVELS[..=3]
    );
}

#[test]
fn arbitern_account_credentials_use_the_exact_eight_venue_shapes() {
    let cases = [
        json!({"alias":"binance","credential":{"venue":"binance","apiKey":"A".repeat(64),"apiSecret":"B".repeat(64)}}),
        json!({"alias":"okx","credential":{"venue":"okx","apiKey":"00000000-0000-0000-0000-000000000000","apiSecret":"a".repeat(32),"passphrase":"password"}}),
        json!({"alias":"bybit","credential":{"venue":"bybit","apiKey":"A".repeat(18),"apiSecret":"B".repeat(36)}}),
        json!({"alias":"bitget","credential":{"venue":"bitget","apiKey":format!("bg_{}", "a".repeat(32)),"apiSecret":"b".repeat(64),"passphrase":"password"}}),
        json!({"alias":"gate","credential":{"venue":"gate","apiKey":"a".repeat(32),"apiSecret":"b".repeat(64)}}),
        json!({"alias":"hyperliquid","credential":{"venue":"hyperliquid","apiPrivateKey":format!("0x{}", "a".repeat(64)),"subAccount":format!("HL:0x{}", "b".repeat(40))}}),
        json!({"alias":"aster","credential":{"venue":"aster","apiPrivateKey":format!("0x{}", "a".repeat(64))}}),
        json!({"alias":"kraken","credential":{"venue":"kraken","spotApiKey":"A".repeat(56),"spotApiSecret":format!("{}==", "B".repeat(86)),"futuresApiKey":"C".repeat(56),"futuresApiSecret":"D".repeat(88)}}),
    ];
    let venues = [
        Venue::Binance,
        Venue::Okx,
        Venue::Bybit,
        Venue::Bitget,
        Venue::Gate,
        Venue::Hyperliquid,
        Venue::Aster,
        Venue::Kraken,
    ];
    for (payload, venue) in cases.into_iter().zip(venues) {
        let account = serde_json::from_value::<ArbiternCreateAccountRequest>(payload)
            .unwrap()
            .into_new_account()
            .unwrap();
        assert_eq!(account.venue, venue);
    }
    assert!(
        serde_json::from_value::<ArbiternCreateAccountRequest>(json!({
            "alias":"bad",
            "credential":{"venue":"binance","apiKey":"short","apiSecret":"short","extra":true}
        }))
        .is_err()
    );
}

#[test]
fn invalid_credential_formats_can_be_saved_for_all_eight_venues() {
    for credential in [
        json!({"venue":"binance","apiKey":"wrong-key","apiSecret":"wrong-secret"}),
        json!({"venue":"okx","apiKey":"wrong-key","apiSecret":"wrong-secret","passphrase":"bad"}),
        json!({"venue":"bybit","apiKey":"wrong-key","apiSecret":"wrong-secret"}),
        json!({"venue":"bitget","apiKey":"wrong-key","apiSecret":"wrong-secret","passphrase":"bad"}),
        json!({"venue":"gate","apiKey":"wrong-key","apiSecret":"wrong-secret"}),
        json!({"venue":"hyperliquid","apiPrivateKey":"wrong-key","subAccount":"invalid-owner"}),
        json!({"venue":"aster","apiPrivateKey":"wrong-key"}),
        json!({"venue":"kraken","spotApiKey":"wrong-key","spotApiSecret":"wrong-secret","futuresApiKey":"wrong-key","futuresApiSecret":"wrong-secret"}),
    ] {
        let account = serde_json::from_value::<ArbiternCreateAccountRequest>(json!({
            "alias":"debug-account", "credential":credential,
        }))
        .unwrap()
        .into_new_account()
        .unwrap();
        assert!(account.exchange_account_id.is_empty());
        assert!(account.enabled_markets.is_empty());
        if account.venue == Venue::Hyperliquid {
            assert_eq!(account.secrets.api_key, "invalid-owner");
        }
    }
    for (api_key, api_secret) in [
        ("", "secret".into()),
        ("key", String::new()),
        ("key", "x".repeat(4097)),
    ] {
        assert!(serde_json::from_value::<ArbiternCreateAccountRequest>(json!({
            "alias":"debug-account", "credential":{"venue":"bybit","apiKey":api_key,"apiSecret":api_secret},
        })).unwrap().into_new_account().is_err());
    }
}

#[test]
fn first_verification_keeps_hyperliquid_opt_in_without_changing_legacy_migration() {
    let discovered = vec![MarketType::Futures, MarketType::Spot];
    assert!(
        rediscovered_account_markets(Venue::Hyperliquid, "", Vec::new(), &discovered).is_empty()
    );
    assert_eq!(
        rediscovered_account_markets(Venue::Hyperliquid, "legacy-id", Vec::new(), &discovered),
        discovered
    );
    assert_eq!(
        rediscovered_account_markets(Venue::Okx, "", Vec::new(), &[MarketType::Spot]),
        vec![MarketType::Spot]
    );
}

#[test]
fn arbitern_account_list_view_has_only_the_source_contract_fields() {
    let view = ArbiternAccountView::from(AccountView {
        id: "local-hash".into(),
        venue: Venue::Binance,
        enabled_markets: vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock],
        available_markets: vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock],
        disabled: false,
        exchange_account_id: "exchange-42".into(),
        alias: "main".into(),
        key_hint: "••••abcd".into(),
        verification_status: AccountVerificationStatus::Verified,
        verified_at: "2026-08-23T00:00:00Z".into(),
        funds_permission_enabled: false,
        wallet_profile: AccountWalletProfile::BinanceClassic,
    });
    let value = serde_json::to_value(view).unwrap();
    assert_eq!(
        value
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<HashSet<_>>(),
        HashSet::from([
            "id".to_owned(),
            "venue".to_owned(),
            "alias".to_owned(),
            "disabled".to_owned(),
            "wallets".to_owned(),
            "enabledMarkets".to_owned(),
        ])
    );
    assert_eq!(value["id"], "exchange-42");
    assert_eq!(value["enabledMarkets"][0], "binance-futures");
    assert!(value.get("runtime").is_none());
    assert!(value.get("key_hint").is_none());
}

#[test]
fn unverified_account_compatibility_view_uses_local_id_and_has_no_wallets() {
    let view = ArbiternAccountView::from(AccountView {
        id: "acct_local".into(),
        venue: Venue::Okx,
        enabled_markets: Vec::new(),
        available_markets: Vec::new(),
        disabled: false,
        exchange_account_id: String::new(),
        alias: "debug-account".into(),
        key_hint: "••••".into(),
        verification_status: AccountVerificationStatus::Unverified,
        verified_at: String::new(),
        funds_permission_enabled: false,
        wallet_profile: AccountWalletProfile::Standard,
    });
    let value = serde_json::to_value(view).unwrap();
    assert_eq!(value["id"], "acct_local");
    assert_eq!(value["wallets"], json!([]));
    assert_eq!(value["enabledMarkets"], json!([]));
}

#[test]
fn arbitern_wallet_topology_preserves_account_modes_and_empty_wallets() {
    let account = |venue, markets: Vec<MarketType>, wallet_profile| AccountView {
        id: "local-hash".into(),
        venue,
        available_markets: markets.clone(),
        enabled_markets: markets,
        disabled: false,
        exchange_account_id: "exchange-42".into(),
        alias: "main".into(),
        key_hint: "••••abcd".into(),
        verification_status: AccountVerificationStatus::Verified,
        verified_at: "2026-08-23T00:00:00Z".into(),
        funds_permission_enabled: false,
        wallet_profile,
    };
    let topology = |account: AccountView| {
        arbitern_account_wallets(&account)
            .into_iter()
            .map(|wallet| (wallet.name, wallet.markets))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        topology(account(
            Venue::Binance,
            vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock],
            AccountWalletProfile::BinancePortfolio,
        )),
        vec![
            ("统一账户".into(), vec!["binance-futures".into()]),
            (
                "现货钱包".into(),
                vec!["binance-spot".into(), "binance-stock".into()],
            ),
        ]
    );
    assert_eq!(
        topology(account(
            Venue::Bybit,
            vec![MarketType::Futures, MarketType::Spot],
            AccountWalletProfile::Standard,
        )),
        vec![(
            "统一交易账户".into(),
            vec!["bybit-futures".into(), "bybit-spot".into()],
        )]
    );
    assert_eq!(
        topology(account(
            Venue::Bitget,
            vec![MarketType::Futures],
            AccountWalletProfile::BitgetClassic,
        )),
        vec![
            ("合约钱包".into(), vec!["bitget-futures".into()]),
            ("现货钱包".into(), Vec::new()),
        ]
    );
    assert_eq!(
        topology(account(
            Venue::Gate,
            vec![MarketType::Futures, MarketType::Stock],
            AccountWalletProfile::GateUnified,
        )),
        vec![
            ("统一账户".into(), vec!["gate-futures".into()]),
            ("股票钱包".into(), vec!["gate-stock".into()]),
        ]
    );
}

#[test]
fn arbitern_wallet_equity_wire_uses_number_or_null_and_hides_internal_route() {
    let wallet = ArbiternAccountWallet {
        name: "合约钱包".into(),
        markets: vec!["binance-futures".into()],
        equity_kind: AccountWalletEquityKind::Futures,
    };
    assert_eq!(
        serde_json::to_value(&wallet).unwrap(),
        json!({"name":"合约钱包","markets":["binance-futures"]})
    );
    assert_eq!(
        serde_json::to_value(ArbiternAccountWalletWithEquity {
            name: wallet.name.clone(),
            markets: wallet.markets.clone(),
            equity: Some(normalized_decimal_json(Decimal::new(12345, 2))),
        })
        .unwrap(),
        json!({"name":"合约钱包","markets":["binance-futures"],"equity":123.45})
    );
    assert_eq!(
        serde_json::to_value(ArbiternAccountWalletWithEquity {
            name: wallet.name,
            markets: wallet.markets,
            equity: None,
        })
        .unwrap(),
        json!({"name":"合约钱包","markets":["binance-futures"],"equity":null})
    );
}

#[tokio::test]
async fn api_errors_have_one_typed_public_envelope() {
    let response = ApiError::bad_request("invalid_formula", "表达式无效。")
        .with_details(json!({"reason":"syntax"}))
        .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        json!({"error":{"code":"invalid_formula","message":"表达式无效。","details":{"reason":"syntax"}}})
    );
}

#[test]
fn formula_evaluation_leg_uses_the_arbitern_market_pair_account_shape() {
    let leg: FormulaEvaluationLegRequest = serde_json::from_value(json!({
        "market": "binance-futures",
        "pair": "BTC-USDT",
        "account": "main"
    }))
    .unwrap();
    assert_eq!(leg.market, "binance-futures");
    assert_eq!(leg.pair, "BTC-USDT");
    assert_eq!(leg.account.as_deref(), Some("main"));
    assert!(
        serde_json::from_value::<FormulaEvaluationLegRequest>(json!({
            "venue": "binance",
            "market_type": "usdm_futures",
            "instrument": "BTCUSDT"
        }))
        .is_err()
    );
}

#[test]
fn metric_and_threshold_parameter_surfaces_match_arbitern() {
    let metric = NumericFormula::parse("#0").unwrap().variables();
    assert!(reject_formula_params(&metric, FormulaEvaluationKind::Metric).is_err());

    let threshold = BooleanFormula::parse("#0 > 1").unwrap().variables();
    reject_formula_params(&threshold, FormulaEvaluationKind::Threshold).unwrap();
    let invalid = BooleanFormula::parse("#1 > 1").unwrap().variables();
    assert!(reject_formula_params(&invalid, FormulaEvaluationKind::Threshold).is_err());
}

#[test]
fn formula_decimal_input_accepts_arbitern_json_numbers_and_scientific_notation() {
    assert_eq!(
        parse_formula_decimal("1.25e2", "scale").unwrap(),
        Decimal::from(125)
    );
    assert!(parse_formula_decimal(" 1", "scale").is_err());
}

#[test]
fn formula_evaluation_requires_numeric_scale_like_arbitern() {
    let numeric = serde_json::from_value::<FormulaEvaluationContextRequest>(json!({
        "scale": 1.25
    }))
    .unwrap();
    assert_eq!(
        numeric.scale.decimal("scale").unwrap(),
        Decimal::new(125, 2)
    );
    assert!(
        serde_json::from_value::<FormulaEvaluationContextRequest>(json!({"scale": "1.25"}))
            .is_err()
    );
    assert!(serde_json::from_value::<FormulaEvaluationContextRequest>(json!({})).is_err());
}

#[test]
fn futures_ratio_create_retains_small_decimal_thresholds_and_default_value_ratio() {
    let request: CreateHedgingRequest = serde_json::from_value(json!({
        "name": "期汇",
        "long": {"market": "binance-futures", "pair": "XAUUSDT", "account": "main"},
        "short": {"market": "binance-futures", "pair": "CLUSDT", "account": "main"},
        "max_position_notional": "500", "enabled": false, "slippage_ticks": 5,
        "futures_ratio": {"entry_ratio": "0.00000001", "exit_ratio": "0.00000002"}
    }))
    .unwrap();
    let config = request.futures_ratio.unwrap();
    assert!(config.is_valid());
    assert_eq!(config.entry_ratio, Decimal::new(1, 8));
    assert_eq!(config.exit_ratio, Decimal::new(2, 8));
    assert_eq!(config.position_value_ratio, Decimal::ONE);
    assert_eq!(config.regression_ratio, None);
    assert_eq!(
        arb_domain::FuturesRatioConfig::from_params(&config.params(request.max_position_notional)),
        Some(config)
    );
}

#[test]
fn spread_threshold_create_accepts_numeric_strings_and_switch_state() {
    let request: CreateHedgingRequest = serde_json::from_value(json!({
        "name": "BTC 跨市场",
        "long": {"market": "binance-futures", "pair": "BTCUSDT", "account": "main"},
        "short": {"market": "okx-futures", "pair": "BTC-USDT-SWAP", "account": "okx-main"},
        "max_position_notional": "1000",
        "entry_spread_bps": "100",
        "exit_spread_bps": "80",
        "enabled": true,
        "slippage_ticks": 5
    }))
    .unwrap();
    assert_eq!(request.name, "BTC 跨市场");
    assert_eq!(request.max_position_notional, Decimal::from(1_000_u32));
    assert_eq!(request.entry_spread_bps, Decimal::from(100_u32));
    assert_eq!(request.exit_spread_bps, Decimal::from(80_u32));
    assert!(request.enabled);
    assert_eq!(request.slippage_ticks, 5);
}

#[test]
fn amount_execution_accepts_positive_position_budget_and_rejects_non_positive() {
    assert!(
        validate_notional_execution(HedgingNotionalExecutionSettings {
            max_position_notional: Decimal::from(1_000_u32),
        })
        .is_ok()
    );
    assert!(
        validate_notional_execution(HedgingNotionalExecutionSettings {
            max_position_notional: Decimal::ZERO,
        })
        .is_err()
    );
}

#[test]
fn arbitern_cursor_codec_is_opaque_url_safe_and_uses_milliseconds() {
    let cursor = EpisodeCursorWire {
        open_time: 1_700_000_000_123,
        id: "episode-1".into(),
    };
    let encoded = encode_arbitern_cursor(&cursor).unwrap();
    assert!(!encoded.contains('='));
    assert!(!encoded.contains('{'));
    let decoded = decode_arbitern_cursor::<EpisodeCursorWire>(Some(encoded), "Episode")
        .unwrap()
        .unwrap();
    assert_eq!(decoded.open_time, 1_700_000_000_123);
    assert_eq!(decoded.id, "episode-1");
    assert_eq!(
        arbitern_milliseconds_to_nanoseconds(decoded.open_time, "openTime").unwrap(),
        1_700_000_000_123_000_000
    );
    assert_eq!(
        arbitern_nanoseconds_to_milliseconds(1_700_000_000_123_999_999),
        1_700_000_000_123
    );
    assert!(decode_arbitern_cursor::<EpisodeCursorWire>(Some("bad".into()), "Episode").is_err());
}

#[test]
fn arbitern_hedging_metrics_limit_is_twenty_four() {
    let limit = (0..24)
        .map(|index| format!("metric-{index}"))
        .collect::<Vec<_>>();
    validate_hedging_metrics(&limit).unwrap();
    let over = (0..25)
        .map(|index| format!("metric-{index}"))
        .collect::<Vec<_>>();
    assert_eq!(
        validate_hedging_metrics(&over).unwrap_err().code,
        "invalid_hedging_query"
    );
}

#[test]
fn arbitern_public_dtos_use_camel_case_numbers_and_millisecond_time() {
    let episode = Episode::open(
        "episode-1".into(),
        "hedging-1".into(),
        HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "main".into(),
        },
        HedgingLeg {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            account_id: "okx-main".into(),
        },
        1_700_000_000_123_999_999,
    );
    let episode = serde_json::to_value(ArbiternEpisodeWire::try_from(episode).unwrap()).unwrap();
    assert_eq!(episode["openTime"], json!(1_700_000_000_123_i64));
    assert_eq!(episode["long"]["market"], "binance-futures");
    assert_eq!(episode["long"]["pair"], "BTCUSDT");
    assert!(episode["longCashFlow"].is_number());
    assert!(episode.get("open_time_ns").is_none());

    let hedging = serde_json::to_value(ArbiternHedgingWire {
        id: "hedging-1".into(),
        long: ArbiternLegWire {
            market: "binance-futures".into(),
            pair: "BTCUSDT".into(),
            account: "main".into(),
        },
        short: ArbiternLegWire {
            market: "okx-futures".into(),
            pair: "BTC-USDT-SWAP".into(),
            account: "okx-main".into(),
        },
        scale: json!(1),
        quantity: json!(2.5),
        status: HedgingStatus::Running,
        strategy: "manual-rebalance".into(),
        params: vec![Some(json!(3.25)), None],
        position_ladder: None,
        created_at: 1_700_000_000_123,
    })
    .unwrap();
    assert_eq!(hedging["createdAt"], json!(1_700_000_000_123_i64));
    assert!(hedging["quantity"].is_number());
    assert!(hedging.get("created_at_ns").is_none());

    let fill = serde_json::to_value(EpisodeFillItemView {
        id: "fill-1".into(),
        order: "order-1".into(),
        pair: "BTCUSDT".into(),
        quantity: json!(0.1),
        price: json!(70_000),
        fee: json!(1.5),
        fee_asset: "USDT".into(),
        reason: ArbiternFillReason::User,
        timestamp: 1_700_000_000_123,
    })
    .unwrap();
    assert_eq!(fill["feeAsset"], "USDT");
    assert_eq!(fill["reason"], "user");
    assert!(fill["fee"].is_number());

    let adjustment = serde_json::to_value(AdjustmentView {
        id: "adjustment-1".into(),
        hedging: "hedging-1".into(),
        strategy: None,
        expression: "1".into(),
        notional: json!(100),
        quantity: json!(0.01),
        timestamp: 1_700_000_000_123,
    })
    .unwrap();
    assert_eq!(adjustment["timestamp"], json!(1_700_000_000_123_i64));
    assert!(adjustment["quantity"].is_number());
    assert!(adjustment.get("timestamp_ns").is_none());
}

#[tokio::test]
async fn funding_page_loads_each_episode_once_per_request() {
    let episode_one = Episode::open(
        "episode-1".into(),
        "hedging-1".into(),
        HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: "main".into(),
        },
        HedgingLeg {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
            account_id: "okx-main".into(),
        },
        1,
    );
    let episode_two = Episode::open(
        "episode-2".into(),
        "hedging-1".into(),
        HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "ETHUSDT".into(),
            account_id: "main".into(),
        },
        HedgingLeg {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "ETH-USDT-SWAP".into(),
            account_id: "okx-main".into(),
        },
        2,
    );
    let funding = vec![
        EpisodeFunding {
            revision: 0,
            event_id: "funding-event-1".into(),
            episode: "episode-1".into(),
            leg: arb_domain::EpisodeLeg::Long,
            payment_id: "payment-1".into(),
            asset: "USDT".into(),
            amount: Decimal::ONE,
            amount_quote: Some(Decimal::ONE),
            timestamp_ns: 1,
        },
        EpisodeFunding {
            revision: 0,
            event_id: "funding-event-2".into(),
            episode: "episode-1".into(),
            leg: arb_domain::EpisodeLeg::Short,
            payment_id: "payment-2".into(),
            asset: "USDT".into(),
            amount: Decimal::ONE,
            amount_quote: Some(Decimal::ONE),
            timestamp_ns: 2,
        },
        EpisodeFunding {
            revision: 0,
            event_id: "funding-event-3".into(),
            episode: "episode-2".into(),
            leg: arb_domain::EpisodeLeg::Long,
            payment_id: "payment-3".into(),
            asset: "USDT".into(),
            amount: Decimal::ONE,
            amount_quote: Some(Decimal::ONE),
            timestamp_ns: 3,
        },
    ];
    let calls = Arc::new(AtomicUsize::new(0));
    let queried_ids = Arc::new(std::sync::Mutex::new(Vec::new()));
    let episodes = HashMap::from([
        (episode_one.id.clone(), episode_one),
        (episode_two.id.clone(), episode_two),
    ]);
    let loaded = load_funding_episodes(&funding, {
        let calls = Arc::clone(&calls);
        let queried_ids = Arc::clone(&queried_ids);
        move |id| {
            calls.fetch_add(1, Ordering::Relaxed);
            queried_ids.lock().unwrap().push(id.clone());
            let episode = episodes.get(&id).cloned();
            async move { Ok(episode) }
        }
    })
    .await
    .unwrap();

    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        queried_ids.lock().unwrap().clone(),
        vec!["episode-1".to_owned(), "episode-2".to_owned()]
    );
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded["episode-1"].long.instrument, "BTCUSDT");
    assert_eq!(loaded["episode-2"].long.instrument, "ETHUSDT");
}

#[test]
fn formula_evaluation_serializes_arbitern_number_null_and_error_union() {
    assert_eq!(
        formula_numeric_value(Ok(Some(Decimal::new(125, 2)))),
        json!(1.25)
    );
    assert_eq!(formula_numeric_value(Ok(None)), serde_json::Value::Null);
    let error = formula_numeric_value(Err(FormulaEvaluationError::DivisionByZero));
    assert!(error.is_string());
    assert_eq!(
        serde_json::to_value(ResourceItems {
            items: vec!["a", "b"]
        })
        .unwrap(),
        json!({"items": ["a", "b"]})
    );
    assert_eq!(
        metric_view(FormulaMetricValue::Number(Decimal::new(125, 2))),
        json!(1.25)
    );
    assert_eq!(
        metric_view(FormulaMetricValue::Null),
        serde_json::Value::Null
    );
    assert!(metric_view(FormulaMetricValue::Error("blocked".into())).is_string());
}

#[test]
fn health_requires_synchronized_accounts_and_a_registered_execution_product() {
    let summary = AccountRuntimeSummary {
        total: 2,
        running: 2,
        waiting: 0,
        stopped: 0,
    };
    assert_eq!(health_readiness(summary, 3), (true, true, Vec::new()));
    assert_eq!(
        health_readiness(summary, 0),
        (true, false, vec!["execution_products_not_ready"])
    );
}

#[test]
fn health_reports_account_sync_blockers_without_the_obsolete_wiring_blocker() {
    let waiting = AccountRuntimeSummary {
        total: 1,
        running: 0,
        waiting: 1,
        stopped: 0,
    };
    assert_eq!(
        health_readiness(waiting, 0),
        (
            false,
            false,
            vec!["account_sync_not_ready", "execution_products_not_ready"]
        )
    );
    let empty = AccountRuntimeSummary {
        total: 0,
        running: 0,
        waiting: 0,
        stopped: 0,
    };
    assert_eq!(
        health_readiness(empty, 0),
        (
            false,
            false,
            vec!["no_accounts", "execution_products_not_ready"]
        )
    );
}

#[tokio::test]
async fn account_verification_retries_transport_failures_within_the_request() {
    let attempts = Arc::new(AtomicU64::new(0));
    let result = retry_account_transport_with_delays(
        Venue::Binance,
        "test",
        {
            let attempts = Arc::clone(&attempts);
            move || {
                let attempt = attempts.fetch_add(1, Ordering::Relaxed);
                async move {
                    if attempt < 2 {
                        Err(AccountDataError::Transport("connection reset".into()))
                    } else {
                        Ok(7_u8)
                    }
                }
            }
        },
        &[Duration::ZERO, Duration::ZERO],
    )
    .await
    .unwrap();

    assert_eq!(result, 7);
    assert_eq!(attempts.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn account_verification_does_not_retry_exchange_rejections() {
    let attempts = Arc::new(AtomicU64::new(0));
    let error = retry_account_transport_with_delays(
        Venue::Binance,
        "test",
        {
            let attempts = Arc::clone(&attempts);
            move || {
                attempts.fetch_add(1, Ordering::Relaxed);
                async {
                    Err::<(), _>(AccountDataError::Rejected {
                        status: 401,
                        code: "-2015".into(),
                        message: "rejected".into(),
                    })
                }
            }
        },
        &[Duration::ZERO, Duration::ZERO],
    )
    .await
    .unwrap_err();

    assert!(matches!(error, AccountDataError::Rejected { .. }));
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
}

#[test]
fn transport_failure_reasons_are_safe_and_actionable() {
    assert_eq!(
        transport_failure_reason("invalid JSON: error decoding response body for url"),
        "响应体被截断或不是交易所 JSON"
    );
    assert_eq!(
        transport_failure_reason("dns lookup failed"),
        "DNS/Fake-IP 解析失败"
    );
    assert_eq!(transport_failure_reason("request timed out"), "连接超时");
}

#[test]
fn control_host_is_always_loopback_only() {
    assert_eq!(
        parse_control_host(None).unwrap(),
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    );
    assert!(parse_control_host(Some("0.0.0.0")).is_err());
    assert!(parse_control_host(Some("192.168.1.10")).is_err());
    assert!(parse_control_host(Some("::1")).unwrap().is_loopback());
}

#[test]
fn auth_is_disabled_by_default_and_only_enabled_explicitly() {
    assert!(!auth_required_value(None));
    assert!(!auth_required_value(Some("false")));
    assert!(auth_required_value(Some("TRUE")));
    assert!(!auth_required_value(Some("1")));
}

#[test]
fn totp_session_gate_only_applies_after_optional_enrollment() {
    assert!(!totp_session_required(false, false));
    assert!(!totp_session_required(false, true));
    assert!(!totp_session_required(true, false));
    assert!(totp_session_required(true, true));
}

fn control_state_path() -> std::path::PathBuf {
    static NEXT_DATABASE: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "arbitern-control-api-{}-{}.sqlite3",
        std::process::id(),
        NEXT_DATABASE.fetch_add(1, Ordering::Relaxed)
    ))
}

fn control_state_at(path: &std::path::Path) -> Arc<dyn ControlStatePort> {
    Arc::new(adapter_sqlite::SqlitePersistenceAdapter::open(path).unwrap())
}

fn control_state() -> Arc<dyn ControlStatePort> {
    control_state_at(&control_state_path())
}

async fn test_opportunity_runtime(
    projection: Arc<ControlProjection>,
    store: Arc<TickStore>,
    changes: Arc<MarketChangeHub>,
    markets: Vec<RegisteredBboMarket>,
    state: Arc<dyn ControlStatePort>,
    shutdown: CancellationToken,
) -> OpportunityRuntime {
    let catalog = Arc::new(PairCatalogStore::new());
    catalog
        .seed(markets.iter().map(|market| {
            PairCatalogEntry::unclassified(
                market.venue,
                market.market_type,
                market.instrument.clone(),
            )
        }))
        .await;
    let routes = markets
        .iter()
        .map(|market| (market.venue, market.market_type))
        .collect::<HashSet<_>>();
    let pipeline_control = Arc::new(TestPipelineControl {
        routes: routes.clone(),
    });
    let subscriptions = Arc::new(
        SubscriptionRegistry::new(
            routes,
            pipeline_control,
            Arc::clone(&store),
            Arc::clone(&changes),
            Arc::new(MarketStore::new()),
        )
        .unwrap(),
    );
    OpportunityRuntime::new(
        projection,
        store,
        changes,
        Arc::new(MarketConfigSnapshot::from_registered_for_test(markets)),
        catalog,
        subscriptions,
        Some("startup".into()),
        shutdown.child_token(),
        state,
        shutdown,
    )
}

fn descriptor() -> FixedPairStrategyDescriptor {
    FixedPairStrategyDescriptor {
        opportunity_id: "btc-okx-binance-usdm".into(),
        first: StrategyMarketDescriptor {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            instrument: "BTC-USDT-SWAP".into(),
        },
        second: StrategyMarketDescriptor {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
        },
    }
}

fn bbo(pair_id: u64, bid: i64, ask: i64) -> FreshBboSnapshot {
    FreshBboSnapshot {
        pair_id: PairId(pair_id),
        bid_price: Decimal::new(bid, 0),
        bid_size: Decimal::new(2, 0),
        ask_price: Decimal::new(ask, 0),
        ask_size: Decimal::new(3, 0),
        frame_version: 1,
        source_sequence: None,
        source_at_ns: 1,
        received_at_ns: 1,
        valid_until_ns: 3_000_000_000,
    }
}

#[tokio::test]
async fn bootstrap_projects_the_latest_strategy_evaluation() {
    let projection = ControlProjection::new(2);
    let descriptor = ProjectionDescriptor::monitor(descriptor());
    let evaluation = PairStrategyEvaluation {
        opportunity_id: "btc-okx-binance-usdm".into(),
        quotes: FreshPairBboSnapshot {
            first: bbo(1, 101, 102),
            second: bbo(2, 99, 100),
        },
        evaluated_at_ns: 2_000_000_000,
        sell_first_buy_second_edge: Decimal::new(1, 2),
        buy_first_sell_second_edge: Decimal::new(-3, 2),
        preferred_direction: PairTradeDirection::SellFirstBuySecond,
        preferred_gross_edge: Decimal::new(1, 2),
        target: None,
    };
    projection
        .update_strategy(
            &descriptor,
            &PairStrategyState::Evaluated(Box::new(evaluation)),
        )
        .await;

    let bootstrap = projection.bootstrap().await;
    assert_eq!(bootstrap.revision, 1);
    assert_eq!(bootstrap.settings.accounts, 2);
    assert_eq!(
        bootstrap.opportunities[0].status,
        OpportunityStatusView::Live
    );
    assert_eq!(bootstrap.opportunities[0].gross_spread_bps, "100");
    assert_eq!(bootstrap.opportunities[0].key_spread_threshold_bps, None);
    assert!(matches!(
        bootstrap.opportunities[0].direction,
        OpportunityDirection::ShortALongB
    ));
    assert_eq!(bootstrap.opportunities[0].a_leg.venue, Venue::Okx);
    assert_eq!(bootstrap.opportunities[0].a_leg.price, "101");
    assert_eq!(bootstrap.opportunities[0].a_leg.size, "2");
    assert_eq!(bootstrap.opportunities[0].b_leg.venue, Venue::Binance);
    assert_eq!(bootstrap.opportunities[0].b_leg.price, "100");
    assert_eq!(bootstrap.opportunities[0].b_leg.size, "3");

    projection
        .update_strategy(&descriptor, &PairStrategyState::WaitingForMarketData)
        .await;
    let waiting = projection.bootstrap().await;
    assert_eq!(waiting.opportunities.len(), 1);
    assert_eq!(
        waiting.opportunities[0].status,
        OpportunityStatusView::WaitingForMarketData
    );
    assert_eq!(waiting.opportunities[0].a_leg.price, "101");

    projection
        .update_strategy(
            &descriptor,
            &PairStrategyState::Blocked(PairBboSnapshotError::MissingMarket { pair_id: PairId(1) }),
        )
        .await;
    let blocked = projection.bootstrap().await;
    assert_eq!(blocked.opportunities.len(), 1);
    assert_eq!(
        blocked.opportunities[0].status,
        OpportunityStatusView::Blocked
    );
    assert_eq!(blocked.opportunities[0].a_leg.price, "101");
}

#[tokio::test(start_paused = true)]
async fn projection_coalesces_bursts_to_one_publish_per_interval() {
    let projection = Arc::new(ControlProjection::new(0));
    let mut events = projection.events.subscribe();
    let evaluated = |ask: i64| {
        PairStrategyState::Evaluated(Box::new(PairStrategyEvaluation {
            opportunity_id: "btc-okx-binance-usdm".into(),
            quotes: FreshPairBboSnapshot {
                first: bbo(1, 101, 102),
                second: bbo(2, 99, ask),
            },
            evaluated_at_ns: 2_000_000_000,
            sell_first_buy_second_edge: Decimal::new(1, 2),
            buy_first_sell_second_edge: Decimal::new(-3, 2),
            preferred_direction: PairTradeDirection::SellFirstBuySecond,
            preferred_gross_edge: Decimal::new(1, 2),
            target: None,
        }))
    };
    let (sender, receiver) = watch::channel(evaluated(100));
    let shutdown = CancellationToken::new();
    let worker = tokio::spawn({
        let projection = projection.clone();
        let shutdown = shutdown.clone();
        async move {
            projection
                .run(
                    ProjectionDescriptor::monitor(descriptor()),
                    receiver,
                    shutdown,
                )
                .await;
        }
    });
    let first: Value = serde_json::from_str(&events.recv().await.unwrap()).unwrap();
    assert_eq!(first["data"]["b_leg"]["price"], "100");

    // 一个发布间隔内的连续 Tick 只产生一条事件，且携带最新报价。
    for ask in 101..=110 {
        sender.send(evaluated(ask)).unwrap();
        tokio::time::sleep(PROJECTION_PUBLISH_INTERVAL / 20).await;
    }
    assert!(events.try_recv().is_err());
    tokio::time::sleep(PROJECTION_PUBLISH_INTERVAL).await;
    let coalesced: Value = serde_json::from_str(&events.recv().await.unwrap()).unwrap();
    assert_eq!(coalesced["data"]["b_leg"]["price"], "110");
    assert_eq!(
        coalesced["revision"],
        first["revision"].as_u64().unwrap() + 1
    );
    assert!(events.try_recv().is_err());

    shutdown.cancel();
    worker.await.unwrap();
}

#[tokio::test]
async fn account_count_change_emits_revisioned_settings_event() {
    let projection = ControlProjection::new(0);
    let mut events = projection.events.subscribe();
    projection.set_account_count(1).await;
    let payload: Value = serde_json::from_str(&events.recv().await.unwrap()).unwrap();
    assert_eq!(payload["type"], "settings_changed");
    assert_eq!(payload["revision"], 1);
    assert_eq!(payload["data"]["accounts"], 1);
}

#[tokio::test]
async fn subscription_before_snapshot_covers_the_initial_revision_boundary() {
    let projection = ControlProjection::new(0);
    let mut events = projection.events.subscribe();

    projection.set_account_count(1).await;
    let snapshot = projection.bootstrap().await;
    let queued: Value = serde_json::from_str(&events.recv().await.unwrap()).unwrap();

    assert_eq!(snapshot.revision, 1);
    assert_eq!(snapshot.settings.accounts, 1);
    assert_eq!(queued["revision"], snapshot.revision);

    projection.set_account_count(2).await;
    let next: Value = serde_json::from_str(&events.recv().await.unwrap()).unwrap();
    assert_eq!(next["revision"], snapshot.revision + 1);
    assert_eq!(next["data"]["accounts"], 2);
}

#[test]
fn supported_account_routes_match_the_current_strategy_legs() {
    assert_eq!(SUPPORTED_ACCOUNT_ROUTES.len(), 20);
    let identities = SUPPORTED_ACCOUNT_ROUTES
        .iter()
        .map(|route| (route.venue, route.market_type))
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(identities.len(), SUPPORTED_ACCOUNT_ROUTES.len());
    assert!(validate_supported_account_route(Venue::Binance, MarketType::UsdmFutures).is_ok());
    assert!(validate_supported_account_route(Venue::Okx, MarketType::Swap).is_ok());
    assert!(validate_supported_account_route(Venue::Binance, MarketType::Spot).is_ok());
    assert!(validate_supported_account_route(Venue::Gate, MarketType::CrossExFutures).is_ok());
    assert!(validate_supported_account_route(Venue::GateCrossEx, MarketType::Swap).is_err());
    assert!(validate_supported_account_route(Venue::Kraken, MarketType::Futures).is_ok());
    assert!(validate_supported_account_route(Venue::Aster, MarketType::Futures).is_ok());
    assert!(validate_supported_account_route(Venue::Aster, MarketType::Spot).is_ok());
    assert!(validate_supported_account_route(Venue::Binance, MarketType::Stock).is_ok());
    let binance_coinm =
        validate_supported_account_route(Venue::Binance, MarketType::CoinmFutures).unwrap_err();
    assert_eq!(binance_coinm.code, "coinm_temporarily_unsupported");
    let bybit_coinm =
        validate_supported_account_route(Venue::Bybit, MarketType::CoinmFutures).unwrap_err();
    assert_eq!(bybit_coinm.code, "coinm_temporarily_unsupported");
    assert!(validate_supported_account_routes(Venue::Gate, &[]).is_ok());
}

#[test]
fn gate_permission_mapping_can_represent_no_write_capability() {
    let markets = gate_markets_from_diagnostics(&adapter_gate::GateConnectionDiagnostics {
        exchange_account_id: "42".into(),
        unified_account: false,
        futures_trade: false,
        spot_trade: false,
        stock_trade: false,
        cross_exchange_enabled: false,
    });
    assert!(markets.is_empty());
}

#[test]
fn hedging_insert_checks_supported_market_without_overriding_user_direction() {
    let unavailable_account_is_still_structurally_valid = HedgingLeg {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: "BTC-USDT-SWAP".into(),
        account_id: "not-currently-loaded".into(),
    };
    assert!(validate_hedging_leg(&unavailable_account_is_still_structurally_valid).is_ok());

    let stock_short = HedgingLeg {
        venue: Venue::Binance,
        market_type: MarketType::Stock,
        instrument: "arbitern".into(),
        account_id: "binance-main".into(),
    };
    assert!(validate_hedging_leg(&stock_short).is_ok());
}

#[test]
fn bybit_contract_permission_discovers_only_linear_products() {
    let markets = bybit_markets_from_diagnostics(&adapter_bybit::BybitConnectionDiagnostics {
        exchange_account_id: "42".into(),
        read_only: false,
        contract_trade: true,
        derivatives_trade: false,
        spot_trade: false,
        withdraw_enabled: false,
    });
    assert_eq!(markets, vec![MarketType::Futures]);
}

#[test]
fn bybit_spot_permission_does_not_invent_a_margin_product() {
    let markets = bybit_markets_from_diagnostics(&adapter_bybit::BybitConnectionDiagnostics {
        exchange_account_id: "42".into(),
        read_only: false,
        contract_trade: false,
        derivatives_trade: false,
        spot_trade: true,
        withdraw_enabled: false,
    });
    assert_eq!(markets, vec![MarketType::Spot]);
}

#[test]
fn hyperliquid_discovery_does_not_auto_enable_account_products() {
    let discovered = vec![MarketType::Futures, MarketType::Spot];
    assert!(
        initially_enabled_account_markets(Venue::Hyperliquid, Vec::new(), &discovered).is_empty()
    );
    assert_eq!(
        initially_enabled_account_markets(Venue::Binance, Vec::new(), &discovered),
        discovered
    );
}

#[test]
fn okx_invalid_timestamp_is_not_reported_as_a_permission_problem() {
    let error = map_account_discovery_error(
        Venue::Okx,
        AccountDataError::Rejected {
            status: 401,
            code: "50112".into(),
            message: "Invalid OK-ACCESS-TIMESTAMP".into(),
        },
    );
    assert_eq!(error.code, "exchange_timestamp_invalid");
    assert!(error.message.contains("UTC 毫秒格式"));
    assert!(!error.message.contains("白名单"));
}

#[test]
fn hyperliquid_discovery_errors_identify_the_actual_wallet_problem() {
    let mismatch = map_account_discovery_error(
        Venue::Hyperliquid,
        AccountDataError::Rejected {
            status: 200,
            code: "hyperliquid_account_mismatch".into(),
            message: "requested address is not a sub-account".into(),
        },
    );
    assert_eq!(mismatch.code, "hyperliquid_wallet_relationship_invalid");
    assert!(mismatch.message.contains("不要填写 API Wallet 地址"));

    let expired = map_account_discovery_error(
        Venue::Hyperliquid,
        AccountDataError::Rejected {
            status: 200,
            code: "hyperliquid_agent_expired".into(),
            message: "authorization expired".into(),
        },
    );
    assert!(expired.message.contains("重新生成并授权"));

    let unapproved = map_account_discovery_error(
        Venue::Hyperliquid,
        AccountDataError::Rejected {
            status: 200,
            code: "hyperliquid_unapproved_key".into(),
            message: "no supported balance".into(),
        },
    );
    assert!(unapproved.message.contains("不是有效的已授权 API Wallet"));
}

#[test]
fn binance_classic_discovery_matches_arbitern_api_restriction_flags() {
    let diagnostics = adapter_binance::BinanceConnectionDiagnostics {
        exchange_account_id: "42".into(),
        api_permissions: Some(adapter_binance::BinanceApiPermissions {
            enable_margin: false,
            enable_spot_and_margin_trading: true,
            enable_futures: true,
        }),
        enable_withdrawals: Some(false),
        portfolio_margin_retail_enabled: false,
    };

    let markets = binance_markets_from_diagnostics(&diagnostics);
    assert_eq!(
        markets,
        vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock,]
    );
}

#[test]
fn binance_portfolio_margin_matches_arbitern_product_discovery() {
    let diagnostics = adapter_binance::BinanceConnectionDiagnostics {
        exchange_account_id: "42".into(),
        api_permissions: None,
        enable_withdrawals: None,
        portfolio_margin_retail_enabled: true,
    };

    let markets = binance_markets_from_diagnostics(&diagnostics);
    assert_eq!(
        markets,
        vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock,]
    );
    assert!(binance_permission_summary(&diagnostics).contains("统一账户✓"));
}

#[test]
fn binance_classic_stock_is_always_discovered_like_arbitern() {
    let diagnostics = adapter_binance::BinanceConnectionDiagnostics {
        exchange_account_id: "42".into(),
        api_permissions: Some(adapter_binance::BinanceApiPermissions {
            enable_margin: false,
            enable_spot_and_margin_trading: false,
            enable_futures: false,
        }),
        enable_withdrawals: Some(false),
        portfolio_margin_retail_enabled: false,
    };

    let markets = binance_markets_from_diagnostics(&diagnostics);
    assert_eq!(markets, vec![MarketType::Stock]);
}

#[test]
fn okx_account_level_controls_swap_without_inventing_margin() {
    let spot_only = adapter_okx::OkxConnectionDiagnostics {
        exchange_account_id: "42".into(),
        can_trade: true,
        can_withdraw: false,
        account_level: "1".into(),
    };
    assert_eq!(
        okx_markets_from_diagnostics(&spot_only).unwrap(),
        vec![MarketType::Spot]
    );

    let unified = adapter_okx::OkxConnectionDiagnostics {
        account_level: "3".into(),
        ..spot_only
    };
    assert_eq!(
        okx_markets_from_diagnostics(&unified).unwrap(),
        vec![MarketType::Swap, MarketType::Spot]
    );
}

#[test]
fn okx_unknown_account_level_fails_closed() {
    let unknown = adapter_okx::OkxConnectionDiagnostics {
        exchange_account_id: "42".into(),
        can_trade: true,
        can_withdraw: false,
        account_level: "future-value".into(),
    };
    let error = okx_markets_from_diagnostics(&unknown).unwrap_err();
    assert_eq!(error.code, "okx_account_level_unsupported");
}

#[test]
fn gate_discovery_returns_all_arbitern_products_under_one_account() {
    let standard = gate_markets_from_diagnostics(&adapter_gate::GateConnectionDiagnostics {
        exchange_account_id: "42".into(),
        unified_account: true,
        futures_trade: true,
        spot_trade: true,
        stock_trade: true,
        cross_exchange_enabled: true,
    });
    assert_eq!(
        standard,
        vec![
            MarketType::Futures,
            MarketType::Spot,
            MarketType::Stock,
            MarketType::CrossExFutures,
            MarketType::CrossExSpot,
        ]
    );
}

#[test]
fn strategy_spec_is_still_constructible_for_control_projection() {
    let spec = PairStrategySpec::new("test", PairId(1), PairId(2)).unwrap();
    assert_eq!(spec.opportunity_id, "test");
}

#[test]
fn log_query_matches_arbitern_arrays_opaque_cursor_and_defaults() {
    let default_query = LogListQuery::from_raw(None).unwrap().into_domain().unwrap();
    assert_eq!(default_query.levels, ALL_OPERATOR_LOG_LEVELS);
    assert_eq!(default_query.limit, 20);
    assert!(default_query.cursor.is_none());

    let cursor = encode_arbitern_cursor(&LogCursorWire {
        timestamp: 1_700_000_000_123,
        id: 7,
    })
    .unwrap();
    let filtered_raw = format!("levels=error&levels=warn&cursor={cursor}&limit=50");
    let filtered = LogListQuery::from_raw(Some(&filtered_raw))
        .unwrap()
        .into_domain()
        .unwrap();
    assert_eq!(
        filtered.levels,
        vec![OperatorLogLevel::Error, OperatorLogLevel::Warn]
    );
    assert_eq!(
        filtered.cursor,
        Some(OperatorLogCursor {
            timestamp: 1_700_000_000_123,
            id: 7
        })
    );
    assert_eq!(filtered.limit, 50);

    let incomplete = LogListQuery::from_raw(Some("cursor=broken")).unwrap_err();
    assert_eq!(incomplete.status, StatusCode::BAD_REQUEST);
}

#[test]
fn log_export_reuses_filters_and_emits_one_json_record_per_line() {
    let query = LogExportQuery::from_raw(Some(
        "levels=error&levels=warn&event=trade.pair.completed&trace=trace-1",
    ))
    .unwrap()
    .into_domain()
    .unwrap();
    assert_eq!(
        query.levels,
        vec![OperatorLogLevel::Error, OperatorLogLevel::Warn]
    );
    assert_eq!(query.event.as_deref(), Some("trade.pair.completed"));
    assert_eq!(query.trace.as_deref(), Some("trace-1"));
    assert_eq!(query.limit, 200);
    assert!(query.cursor.is_none());

    let page = OperatorLogPage {
        items: vec![OperatorLogRecord {
            id: 7,
            timestamp: 1_700_000_000_123,
            level: OperatorLogLevel::Warn,
            event: "trade.pair.completed".into(),
            trace: Some("trace-1".into()),
            message: "pair execution completed".into(),
            data: Some(serde_json::json!({"hedging":"hedging-1"})),
        }],
        cursor: None,
    };
    let body = String::from_utf8(encode_log_export_page(&page).unwrap().to_vec()).unwrap();
    let lines = body.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 1);
    let record: OperatorLogRecord = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(record, page.items[0]);

    let pagination_fields = LogExportQuery::from_raw(Some("limit=20")).unwrap_err();
    assert_eq!(pagination_fields.status, StatusCode::BAD_REQUEST);
}

#[test]
fn episode_queries_match_arbitern_filters_and_composite_cursors() {
    let strategy_cursor = encode_arbitern_cursor(&"strategy-1".to_owned()).unwrap();
    let strategy = StrategyListQuery {
        source: Some(StrategySource::Builtin),
        cursor: Some(strategy_cursor),
        limit: Some(0),
    }
    .into_domain()
    .unwrap();
    assert_eq!(strategy.source, StrategySource::Builtin);
    assert_eq!(strategy.cursor.as_deref(), Some("strategy-1"));
    assert_eq!(strategy.limit, 0);

    let hedging_cursor = encode_arbitern_cursor(&HedgingCursorWire {
        created_at: 1_700_000_000_123,
        id: "hedging-1".into(),
    })
    .unwrap();
    let hedging_raw = format!(
        "search=btc&strategy=spread-grid&statuses=running&statuses=reduce-only&cursor={hedging_cursor}&limit=20"
    );
    let hedging = HedgingListQuery::from_raw(Some(&hedging_raw))
        .unwrap()
        .into_domain()
        .unwrap();
    assert_eq!(
        hedging.statuses,
        vec![HedgingStatus::Running, HedgingStatus::ReduceOnly]
    );
    assert_eq!(
        hedging.cursor,
        Some(HedgingCursor {
            created_at_ns: 1_700_000_000_123_000_000,
            id: "hedging-1".into(),
        })
    );

    let episode_cursor = encode_arbitern_cursor(&EpisodeCursorWire {
        open_time: 1_700_000_000_123,
        id: "episode-1".into(),
    })
    .unwrap();
    let episode_raw = format!(
        "search=btc&statuses=%5B%22open%22%2C%22closed%22%5D&cursor={episode_cursor}&limit=20"
    );
    let query = EpisodeListQuery::from_raw(Some(&episode_raw))
        .unwrap()
        .into_domain()
        .unwrap();
    assert_eq!(
        query.statuses,
        vec![EpisodeStatus::Open, EpisodeStatus::Closed]
    );
    assert_eq!(
        query.cursor,
        Some(EpisodeCursor {
            open_time_ns: 1_700_000_000_123_000_000,
            id: "episode-1".into(),
        })
    );

    let incomplete = EpisodeEventListQuery {
        cursor: Some("not-a-arbitern-cursor".into()),
        ..EpisodeEventListQuery::default()
    }
    .into_domain()
    .unwrap_err();
    assert_eq!(incomplete.status, StatusCode::BAD_REQUEST);

    let adjustment_cursor = encode_arbitern_cursor(&AdjustmentCursorWire {
        timestamp: 1_700_000_000_124,
        id: "adjustment-1".into(),
    })
    .unwrap();
    let adjustment = AdjustmentCursorQuery {
        cursor: Some(adjustment_cursor),
        limit: Some(20),
    }
    .into_domain(AdjustmentScope::Hedging("hedging-1".into()))
    .unwrap();
    assert_eq!(
        adjustment.scope,
        AdjustmentScope::Hedging("hedging-1".into())
    );
    assert_eq!(
        adjustment.cursor,
        Some(AdjustmentCursor {
            timestamp_ns: 1_700_000_000_124_000_000,
            id: "adjustment-1".into(),
        })
    );
}

#[tokio::test]
async fn runtime_deletes_a_monitor_and_persists_its_tombstone() {
    let first = RegisteredBboMarket {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: "BTC-USDT-SWAP".into(),
        pair_id: PairId(1),
    };
    let second = RegisteredBboMarket {
        venue: Venue::Binance,
        market_type: MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        pair_id: PairId(2),
    };
    let store = Arc::new(TickStore::new());
    let changes = Arc::new(MarketChangeHub::new());
    let active = HashSet::from([first.pair_id, second.pair_id]);
    store.reset(active.clone()).await;
    changes.reset(active).await;
    let shutdown = CancellationToken::new();
    let projection = Arc::new(ControlProjection::new(0));
    let control_state = control_state();
    let runtime = test_opportunity_runtime(
        projection,
        store,
        changes,
        vec![first, second],
        Arc::clone(&control_state),
        shutdown,
    )
    .await;

    let created = runtime
        .create(CreateOpportunityRequest {
            first: CreateOpportunityLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
            },
            second: CreateOpportunityLeg {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
            },
            key_spread_threshold_bps: None,
            regression_ratio: None,
        })
        .await
        .unwrap();
    assert!(
        runtime
            .tasks
            .lock()
            .await
            .contains_key(&created.opportunity_id)
    );

    runtime.delete(&created.opportunity_id).await.unwrap();

    assert!(
        !runtime
            .tasks
            .lock()
            .await
            .contains_key(&created.opportunity_id)
    );
    assert!(
        control_state
            .list_pair_definitions()
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        control_state
            .list_deleted_pair_definition_ids()
            .await
            .unwrap(),
        vec![created.opportunity_id]
    );
}

#[tokio::test]
async fn runtime_updates_a_monitor_without_replacing_its_identity() {
    let first = RegisteredBboMarket {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: "BTC-USDT-SWAP".into(),
        pair_id: PairId(1),
    };
    let second = RegisteredBboMarket {
        venue: Venue::Binance,
        market_type: MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        pair_id: PairId(2),
    };
    let replacement_second = RegisteredBboMarket {
        venue: Venue::Binance,
        market_type: MarketType::UsdmFutures,
        instrument: "ETHUSDT".into(),
        pair_id: PairId(3),
    };
    let store = Arc::new(TickStore::new());
    let changes = Arc::new(MarketChangeHub::new());
    let active = HashSet::from([first.pair_id, second.pair_id, replacement_second.pair_id]);
    store.reset(active.clone()).await;
    changes.reset(active).await;
    let shutdown = CancellationToken::new();
    let projection = Arc::new(ControlProjection::new(0));
    let control_state = control_state();
    let runtime = test_opportunity_runtime(
        projection,
        store,
        changes,
        vec![first, second, replacement_second],
        Arc::clone(&control_state),
        shutdown.clone(),
    )
    .await;

    let created = runtime
        .create(CreateOpportunityRequest {
            first: CreateOpportunityLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
            },
            second: CreateOpportunityLeg {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
            },
            key_spread_threshold_bps: None,
            regression_ratio: None,
        })
        .await
        .unwrap();
    let created_at_ns = control_state.list_pair_definitions().await.unwrap()[0].created_at_ns;

    let updated = runtime
        .update(
            &created.opportunity_id,
            CreateOpportunityRequest {
                first: CreateOpportunityLeg {
                    venue: Venue::Okx,
                    market_type: MarketType::Swap,
                    instrument: "BTC-USDT-SWAP".into(),
                },
                second: CreateOpportunityLeg {
                    venue: Venue::Binance,
                    market_type: MarketType::UsdmFutures,
                    instrument: "ETHUSDT".into(),
                },
                key_spread_threshold_bps: Some(Decimal::new(25, 0)),
                regression_ratio: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(updated.opportunity_id, created.opportunity_id);
    assert_eq!(updated.second.instrument, "ETHUSDT");
    let definitions = control_state.list_pair_definitions().await.unwrap();
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].id, created.opportunity_id);
    assert_eq!(definitions[0].created_at_ns, created_at_ns);
    assert_eq!(definitions[0].second.instrument, "ETHUSDT");
    assert_eq!(
        definitions[0].key_spread_threshold_bps,
        Some(Decimal::new(25, 0))
    );
    assert!(
        runtime
            .tasks
            .lock()
            .await
            .contains_key(&created.opportunity_id)
    );

    shutdown.cancel();
    runtime.join().await;
}

#[tokio::test]
async fn runtime_deleting_the_startup_monitor_cancels_it_across_restart() {
    let shutdown = CancellationToken::new();
    let state = control_state();
    let runtime = test_opportunity_runtime(
        Arc::new(ControlProjection::new(0)),
        Arc::new(TickStore::new()),
        Arc::new(MarketChangeHub::new()),
        Vec::new(),
        Arc::clone(&state),
        shutdown,
    )
    .await;

    runtime.delete("startup").await.unwrap();
    assert!(runtime.fixed_strategy_shutdown.is_cancelled());

    let restarted = test_opportunity_runtime(
        Arc::new(ControlProjection::new(0)),
        Arc::new(TickStore::new()),
        Arc::new(MarketChangeHub::new()),
        Vec::new(),
        state,
        CancellationToken::new(),
    )
    .await;
    restarted.restore().await.unwrap();
    assert!(restarted.fixed_strategy_shutdown.is_cancelled());
    assert!(matches!(
        restarted.delete("startup").await,
        Err(ApiError {
            status: StatusCode::NOT_FOUND,
            ..
        })
    ));
}

#[tokio::test]
async fn runtime_tombstones_legacy_pair_target_strategy_on_restore() {
    let first = RegisteredBboMarket {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: "BTC-USDT-SWAP".into(),
        pair_id: PairId(1),
    };
    let second = RegisteredBboMarket {
        venue: Venue::Binance,
        market_type: MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        pair_id: PairId(2),
    };
    let definition = PairDefinition {
        id: "strategy-7".into(),
        kind: PairDefinitionKind::Strategy,
        first: PairDefinitionLeg {
            venue: first.venue,
            market_type: first.market_type,
            instrument: first.instrument.clone(),
            slippage_ticks: Some(5),
        },
        second: PairDefinitionLeg {
            venue: second.venue,
            market_type: second.market_type,
            instrument: second.instrument.clone(),
            slippage_ticks: Some(5),
        },
        target_position: Some(Decimal::ONE),
        entry_threshold_bps: Some(Decimal::TEN),
        exit_threshold_bps: Some(Decimal::ZERO),
        key_spread_threshold_bps: None,
        regression_ratio: None,
        created_at_ns: 1,
    };
    let control_state = control_state();
    control_state
        .insert_pair_definition(definition.clone())
        .await
        .unwrap();
    let store = Arc::new(TickStore::new());
    let changes = Arc::new(MarketChangeHub::new());
    let active = std::collections::HashSet::from([first.pair_id, second.pair_id]);
    store.reset(active.clone()).await;
    changes.reset(active).await;
    let shutdown = CancellationToken::new();
    let projection = Arc::new(ControlProjection::new(0));
    let runtime = test_opportunity_runtime(
        Arc::clone(&projection),
        store,
        changes,
        vec![first, second],
        Arc::clone(&control_state),
        shutdown.clone(),
    )
    .await;

    runtime.restore().await.unwrap();
    let bootstrap = projection.bootstrap().await;
    assert!(bootstrap.opportunities.is_empty());
    assert!(runtime.tasks.lock().await.is_empty());
    assert!(
        control_state
            .list_pair_definitions()
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        control_state
            .list_deleted_pair_definition_ids()
            .await
            .unwrap(),
        vec![definition.id]
    );
    shutdown.cancel();
    runtime.join().await;
}

#[tokio::test]
async fn runtime_restores_persisted_monitor_without_pair_catalog_snapshot() {
    let definition = PairDefinition {
        id: "monitor-1".into(),
        kind: PairDefinitionKind::Opportunity,
        first: PairDefinitionLeg {
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: "AAVEUSDC".into(),
            slippage_ticks: None,
        },
        second: PairDefinitionLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "AAVEUSDC".into(),
            slippage_ticks: None,
        },
        target_position: None,
        entry_threshold_bps: None,
        exit_threshold_bps: None,
        key_spread_threshold_bps: None,
        regression_ratio: None,
        created_at_ns: 1,
    };
    let control_state = control_state();
    control_state
        .insert_pair_definition(definition.clone())
        .await
        .unwrap();
    let tick_store = Arc::new(TickStore::new());
    let market_changes = Arc::new(MarketChangeHub::new());
    let routes = HashSet::from([
        (Venue::Binance, MarketType::Spot),
        (Venue::Binance, MarketType::UsdmFutures),
    ]);
    let subscriptions = Arc::new(
        SubscriptionRegistry::new(
            routes.clone(),
            Arc::new(TestPipelineControl { routes }),
            Arc::clone(&tick_store),
            Arc::clone(&market_changes),
            Arc::new(MarketStore::new()),
        )
        .unwrap(),
    );
    let shutdown = CancellationToken::new();
    let runtime = OpportunityRuntime::new(
        Arc::new(ControlProjection::new(0)),
        tick_store,
        market_changes,
        Arc::new(MarketConfigSnapshot::from_registered_for_test(Vec::new())),
        Arc::new(PairCatalogStore::new()),
        subscriptions,
        None,
        shutdown.child_token(),
        control_state,
        shutdown.clone(),
    );

    runtime.restore().await.unwrap();

    assert!(runtime.tasks.lock().await.contains_key(&definition.id));
    shutdown.cancel();
    runtime.join().await;
}

#[tokio::test]
async fn runtime_creates_an_unnamed_market_monitor() {
    let first = RegisteredBboMarket {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: "BTC-USDT-SWAP".into(),
        pair_id: PairId(1),
    };
    let second = RegisteredBboMarket {
        venue: Venue::Binance,
        market_type: MarketType::Spot,
        instrument: "BTCUSDT".into(),
        pair_id: PairId(2),
    };
    let store = Arc::new(TickStore::new());
    let changes = Arc::new(MarketChangeHub::new());
    let active = std::collections::HashSet::from([first.pair_id, second.pair_id]);
    store.reset(active.clone()).await;
    changes.reset(active).await;
    let shutdown = CancellationToken::new();
    let projection = Arc::new(ControlProjection::new(0));
    let runtime = test_opportunity_runtime(
        Arc::clone(&projection),
        store,
        changes,
        vec![first, second],
        control_state(),
        shutdown.clone(),
    )
    .await;

    let created = runtime
        .create(CreateOpportunityRequest {
            first: CreateOpportunityLeg {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
            },
            second: CreateOpportunityLeg {
                venue: Venue::Binance,
                market_type: MarketType::Spot,
                instrument: "BTCUSDT".into(),
            },
            key_spread_threshold_bps: None,
            regression_ratio: None,
        })
        .await
        .unwrap();

    assert_eq!(created.opportunity_id, "monitor-1");
    assert_eq!(created.first.instrument, "BTC-USDT-SWAP");
    assert_eq!(created.second.instrument, "BTCUSDT");
    shutdown.cancel();
    runtime.join().await;
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn control_state_workflow_preserves_monitor_and_hedging_data_across_reopen() {
    let monitor_first = RegisteredBboMarket {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: "BTC-USDT-SWAP".into(),
        pair_id: PairId(11),
    };
    let monitor_second = RegisteredBboMarket {
        venue: Venue::Binance,
        market_type: MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        pair_id: PairId(12),
    };
    let monitor_replacement = RegisteredBboMarket {
        venue: Venue::Binance,
        market_type: MarketType::UsdmFutures,
        instrument: "ETHUSDT".into(),
        pair_id: PairId(13),
    };
    let state_path = control_state_path();
    let state = control_state_at(&state_path);

    // The monitor portion uses OpportunityRuntime + ControlStatePort directly. It does not
    // construct the HTTP router or ControlApiState.
    let monitor_id;
    {
        let store = Arc::new(TickStore::new());
        let changes = Arc::new(MarketChangeHub::new());
        let active = HashSet::from([
            monitor_first.pair_id,
            monitor_second.pair_id,
            monitor_replacement.pair_id,
        ]);
        store.reset(active.clone()).await;
        changes.reset(active).await;
        let shutdown = CancellationToken::new();
        let runtime = test_opportunity_runtime(
            Arc::new(ControlProjection::new(0)),
            store,
            changes,
            vec![
                monitor_first.clone(),
                monitor_second.clone(),
                monitor_replacement.clone(),
            ],
            Arc::clone(&state),
            shutdown.clone(),
        )
        .await;

        let created = runtime
            .create(CreateOpportunityRequest {
                first: CreateOpportunityLeg {
                    venue: monitor_first.venue,
                    market_type: monitor_first.market_type,
                    instrument: monitor_first.instrument.clone(),
                },
                second: CreateOpportunityLeg {
                    venue: monitor_second.venue,
                    market_type: monitor_second.market_type,
                    instrument: monitor_second.instrument.clone(),
                },
                key_spread_threshold_bps: Some(Decimal::from(20_u32)),
                regression_ratio: None,
            })
            .await
            .unwrap();
        monitor_id = created.opportunity_id.clone();
        let original_created_at_ns = state.list_pair_definitions().await.unwrap()[0].created_at_ns;

        let updated = runtime
            .update(
                &monitor_id,
                CreateOpportunityRequest {
                    first: CreateOpportunityLeg {
                        venue: monitor_first.venue,
                        market_type: monitor_first.market_type,
                        instrument: monitor_first.instrument.clone(),
                    },
                    second: CreateOpportunityLeg {
                        venue: monitor_replacement.venue,
                        market_type: monitor_replacement.market_type,
                        instrument: monitor_replacement.instrument.clone(),
                    },
                    key_spread_threshold_bps: Some(Decimal::from(25_u32)),
                    regression_ratio: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.opportunity_id, monitor_id);
        let definition = state.list_pair_definitions().await.unwrap();
        assert_eq!(definition.len(), 1);
        assert_eq!(definition[0].id, monitor_id);
        assert_eq!(definition[0].created_at_ns, original_created_at_ns);
        assert_eq!(definition[0].second.instrument, "ETHUSDT");
        assert_eq!(
            definition[0].key_spread_threshold_bps,
            Some(Decimal::from(25_u32))
        );

        runtime.delete(&monitor_id).await.unwrap();
        assert!(state.list_pair_definitions().await.unwrap().is_empty());
        assert_eq!(
            state.list_deleted_pair_definition_ids().await.unwrap(),
            vec![monitor_id.clone()]
        );

        shutdown.cancel();
        runtime.join().await;
    }

    // Model the bps values after the UI conversion, while limiting this test to the Rust
    // control-state layer. This does not exercise the browser's percentage conversion itself.
    let entry_spread_bps = Decimal::new(8, 1) * Decimal::from(100_u32); // 0.8% = 80 bps
    let exit_spread_bps = Decimal::new(1, 1) * Decimal::from(100_u32); // 0.1% = 10 bps
    let create_request: CreateHedgingRequest = serde_json::from_value(json!({
        "name": "BTC 跨市场",
        "long": {"market": "binance-futures", "pair": "BTCUSDT", "account": "binance-main"},
        "short": {"market": "okx-futures", "pair": "BTC-USDT-SWAP", "account": "okx-main"},
        "max_position_notional": "1000",
        "entry_spread_bps": entry_spread_bps.to_string(),
        "exit_spread_bps": exit_spread_bps.to_string(),
        "execution_mode": "boost",
        "enabled": false,
        "slippage_ticks": 5
    }))
    .unwrap();
    assert_eq!(create_request.name, "BTC 跨市场");
    assert_eq!(create_request.entry_spread_bps, entry_spread_bps);
    assert_eq!(create_request.exit_spread_bps, exit_spread_bps);
    assert_eq!(create_request.execution_mode, TradingMode::Boost);

    let hedging_id = "hedging-workflow-id".to_owned();
    let long = HedgingLeg {
        venue: Venue::Binance,
        market_type: MarketType::UsdmFutures,
        instrument: "BTCUSDT".into(),
        account_id: "binance-main".into(),
    };
    let short = HedgingLeg {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: "BTC-USDT-SWAP".into(),
        account_id: "okx-main".into(),
    };
    let created_at_ns = 1_700_000_000_123_000_000;
    state
        .insert_hedging(HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: hedging_id.clone(),
                    long: long.clone(),
                    short: short.clone(),
                    scale: Decimal::ONE,
                    quantity: Decimal::ZERO,
                    status: HedgingStatus::Disabled,
                    strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                    params: vec![
                        Some(Decimal::from(1_000_u32)),
                        Some(entry_spread_bps),
                        Some(exit_spread_bps),
                    ],
                    position_ladder: None,
                    created_at_ns,
                },
                display_name: create_request.name.clone(),
                keyword: "btc_跨市场|binance|usdm_futures|btcusdt|okx|swap|btc-usdt-swap".into(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings {
                mode: create_request.execution_mode,
                notional: None,
                long_slippage_ticks: 5,
                short_slippage_ticks: 5,
                ..HedgingExecutionSettings::default()
            },
        })
        .await
        .unwrap();
    let created = state.load_hedging(&hedging_id).await.unwrap().unwrap();
    assert_eq!(created.state.display_name, "BTC 跨市场");
    assert_ne!(created.state.display_name, created.state.hedging.id);
    assert_eq!(created.state.hedging.status, HedgingStatus::Disabled);
    assert_eq!(created.state.hedging.params[1], Some(entry_spread_bps));
    assert_eq!(created.state.hedging.params[2], Some(exit_spread_bps));
    assert_eq!(created.execution.mode, TradingMode::Boost);
    assert!(created.execution.notional.is_none());

    state.close_hedging(&hedging_id).await.unwrap();
    let closed = state.load_hedging(&hedging_id).await.unwrap().unwrap();
    assert_eq!(closed.state.hedging.status, HedgingStatus::ReduceOnly);
    assert_eq!(closed.state.hedging.quantity, Decimal::ZERO);
    assert_eq!(closed.state.hedging.long, created.state.hedging.long);
    assert_eq!(closed.state.hedging.short, created.state.hedging.short);
    assert_eq!(closed.state.hedging.scale, created.state.hedging.scale);
    assert_eq!(closed.state.hedging.params, created.state.hedging.params);
    assert_eq!(closed.execution, created.execution);

    // Persist the same fields an API update candidate would carry: rename, swap both legs, keep
    // disabled state, and replace execution/threshold fields under the stable ID. This test
    // intentionally does not invoke the HTTP handlers in control_api_hedgings.rs
    // (create_hedging/update_hedging/delete_hedging/swap_hedging_legs) or apply_hedging_update;
    // their direct unit coverage lives in that module.
    let mut next = created.state.hedging.clone();
    std::mem::swap(&mut next.long, &mut next.short);
    next.quantity = Decimal::ZERO;
    next.status = HedgingStatus::Disabled;
    next.params = vec![
        Some(Decimal::from(1_200_u32)),
        Some(Decimal::from(120_u32)),
        Some(Decimal::from(20_u32)),
    ];
    let update_name = "BTC 跨市场换腿";
    let execution = HedgingExecutionSettings {
        mode: TradingMode::Slow,
        notional: Some(HedgingNotionalExecutionSettings {
            max_position_notional: Decimal::from(1_200_u32),
        }),
        long_slippage_ticks: 7,
        short_slippage_ticks: 7,
        ..HedgingExecutionSettings::default()
    };
    let stored = state
        .update_hedging(
            HedgingUpdate {
                id: hedging_id.clone(),
                display_name: update_name.into(),
                long: next.long.clone(),
                short: next.short.clone(),
                scale: next.scale,
                quantity: next.quantity,
                status: next.status,
                strategy: next.strategy.clone(),
                params: next.params.clone(),
                position_ladder: None,
                execution,
            },
            "btc_跨市场换腿|okx|swap|btc-usdt-swap|binance|usdm_futures|btcusdt".into(),
        )
        .await
        .unwrap();
    assert_eq!(stored.hedging.id, hedging_id);
    assert_eq!(stored.display_name, "BTC 跨市场换腿");
    assert_eq!(stored.hedging.long, short);
    assert_eq!(stored.hedging.short, long);
    assert_eq!(stored.hedging.params, next.params);
    let updated_record = state.load_hedging(&hedging_id).await.unwrap().unwrap();
    assert_eq!(
        updated_record
            .execution
            .notional
            .unwrap()
            .max_position_notional,
        Decimal::from(1_200_u32)
    );
    assert_eq!(updated_record.execution.long_slippage_ticks, 7);
    assert_eq!(updated_record.execution.short_slippage_ticks, 7);
    assert_eq!(updated_record.execution.mode, TradingMode::Slow);

    drop(state);
    let reopened = control_state_at(&state_path);
    let persisted = reopened.load_hedging(&hedging_id).await.unwrap().unwrap();
    assert_eq!(persisted.state.hedging.id, hedging_id);
    assert_eq!(persisted.state.display_name, "BTC 跨市场换腿");
    assert_eq!(persisted.state.hedging.long, short);
    assert_eq!(persisted.state.hedging.short, long);
    assert_eq!(persisted.state.hedging.status, HedgingStatus::Disabled);
    assert_eq!(persisted.state.hedging.params, next.params);
    assert_eq!(persisted.state.hedging.created_at_ns, created_at_ns);
    assert_eq!(persisted.state.written_notional, None);
    assert_eq!(
        persisted.execution.notional.unwrap().max_position_notional,
        Decimal::from(1_200_u32)
    );
    assert_eq!(persisted.execution.long_slippage_ticks, 7);
    assert_eq!(persisted.execution.short_slippage_ticks, 7);
    assert_eq!(persisted.execution.mode, TradingMode::Slow);
    assert_eq!(
        reopened.list_deleted_pair_definition_ids().await.unwrap(),
        vec![monitor_id.clone()]
    );

    reopened.delete_hedging(&hedging_id).await.unwrap();
    drop(reopened);
    let reopened_after_delete = control_state_at(&state_path);
    assert!(
        reopened_after_delete
            .load_hedging(&hedging_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        reopened_after_delete
            .list_deleted_pair_definition_ids()
            .await
            .unwrap(),
        vec![monitor_id]
    );
}

#[test]
fn arbitern_exchange_stream_payloads_preserve_the_public_wire_shape() {
    let leg = ArbiternLegWire {
        market: "binance-futures".into(),
        pair: "BTCUSDT".into(),
        account: "main".into(),
    };
    let fill = ExchangeFillStreamView {
        fill: EpisodeFillItemView {
            id: "fill-1".into(),
            order: "order-1".into(),
            pair: "BTCUSDT".into(),
            quantity: json!("0.01"),
            price: json!(100),
            fee: json!("0.1"),
            fee_asset: "USDT".into(),
            reason: ArbiternFillReason::User,
            timestamp: 1_000,
        },
        leg: leg.clone(),
        pair_name: Some("BTC/USDT".into()),
    };
    assert_eq!(
        serde_json::to_value(fill).unwrap(),
        json!({
            "fill": {
                "id": "fill-1",
                "order": "order-1",
                "pair": "BTCUSDT",
                "quantity": "0.01",
                "price": 100,
                "fee": "0.1",
                "feeAsset": "USDT",
                "reason": "user",
                "timestamp": 1000
            },
            "leg": {
                "market": "binance-futures",
                "pair": "BTCUSDT",
                "account": "main"
            },
            "pairName": "BTC/USDT"
        })
    );

    let alert = ExchangeAlertStreamView {
        leg,
        stage: arb_domain::ExchangeAlertStage::Prepare,
        reason: "prepare failed".into(),
        timestamp: 2_000,
        pair_name: None,
    };
    assert_eq!(
        serde_json::to_value(alert).unwrap(),
        json!({
            "leg": {
                "market": "binance-futures",
                "pair": "BTCUSDT",
                "account": "main"
            },
            "stage": "prepare",
            "reason": "prepare failed",
            "timestamp": 2000
        })
    );
}
