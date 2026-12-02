//! 用固定公開行情與本地令牌測試 Core REST 路由和訂閱不變性。
//! 夾具由內存 Store 與模擬管線提供，測試不依賴交易所連線或生產啓動流程。

use super::*;
use arb_domain::{InstrumentKind, MarketFrame, ReferenceData, RiskLimitSource, Subscription};
use arb_engine_core::{MarketChangeHub, SubscriptionRegistry};
use arb_ports::{AuthPort, MarketPipelineControl, MarketRoute, SubscriptionCoordinator};
use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use std::{collections::HashSet, sync::Mutex};
use tower::ServiceExt;

const CONTRACT: &str = "okx:swap:BTC-USDT-SWAP";
const SPOT: &str = "okx:spot:BTC-USDT";

#[derive(Default)]
struct PipelineFixture(Mutex<Vec<HashSet<Subscription>>>);

#[async_trait::async_trait]
impl MarketPipelineControl for PipelineFixture {
    fn supports(&self, route: MarketRoute) -> bool {
        route == (Venue::Okx, MarketType::Swap)
    }

    async fn reconcile(
        &self,
        _: MarketRoute,
        desired: HashSet<Subscription>,
    ) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(desired);
        Ok(())
    }
}

async fn request(app: &Router, path: &str, token: Option<&str>) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder().uri(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn read_routes_enforce_scopes_and_preserve_fixture_subscriptions() {
    let tokens = crate::test_support::access_token_service();
    let catalog_token = tokens
        .issue(
            "catalog fixture".into(),
            [AccessTokenScope::ReadCatalog].into(),
            1,
        )
        .await
        .unwrap();
    let markets_token = tokens
        .issue(
            "market fixture".into(),
            [AccessTokenScope::ReadMarkets].into(),
            1,
        )
        .await
        .unwrap();
    let catalog = Arc::new(PairCatalogStore::new());
    let ticks = Arc::new(TickStore::new());
    let market_store = Arc::new(MarketStore::new());
    let pipelines = Arc::new(PipelineFixture::default());
    let changes = Arc::new(MarketChangeHub::new());
    let registry = SubscriptionRegistry::new(
        [(Venue::Okx, MarketType::Swap)],
        pipelines.clone(),
        ticks.clone(),
        changes.clone(),
        market_store.clone(),
    )
    .unwrap();
    let contract =
        PairCatalogEntry::new(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "BTC", "USDT");
    let spot = PairCatalogEntry::new(Venue::Okx, MarketType::Spot, "BTC-USDT", "BTC", "USDT");
    catalog.seed([contract.clone(), spot.clone()]).await;
    registry.ensure_bbo(&contract).await.unwrap();
    let subscriptions = pipelines.0.lock().unwrap().clone();
    assert_eq!(subscriptions.len(), 1);
    assert_eq!(subscriptions[0].len(), 1);

    let observed = 1_700_000_000_000_000_000;
    market_store
        .apply(ReferenceData::Instrument(Box::new(InstrumentMetadata {
            pair: CONTRACT.into(),
            venue: contract.venue,
            market_type: contract.market_type,
            instrument: contract.instrument.clone(),
            base_asset: contract.base_asset.clone(),
            quote_asset: contract.quote_asset.clone(),
            settle_asset: Some("USDT".into()),
            instrument_kind: InstrumentKind::Perpetual,
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: Some(Decimal::new(1, 1)),
            quantity_step: Some(Decimal::new(1, 3)),
            min_quantity: Some(Decimal::new(2, 3)),
            max_market_quantity: None,
            min_notional: None,
            status: "live".into(),
            trading_status: InstrumentTradingStatus::Trading,
            risk_limit_source: RiskLimitSource::NotApplicable,
            maintenance_margin_tiers: None,
            time: observed,
            timeliness: 0,
            source: "fixture".into(),
        })))
        .await;
    ticks
        .apply(
            MarketFrame::new(
                contract.pair_id(),
                Some(42),
                observed,
                50,
                [
                    (TickType::BidPrice, Decimal::new(100, 0)),
                    (TickType::BidSize, Decimal::ONE),
                    (TickType::AskPrice, Decimal::new(101, 0)),
                    (TickType::AskSize, Decimal::TWO),
                ],
            )
            .unwrap(),
        )
        .await
        .unwrap();
    ticks
        .apply(
            MarketFrame::new(
                contract.pair_id(),
                None,
                observed + 1,
                50,
                [
                    (TickType::FundingRateNext, Decimal::new(1, 4)),
                    (
                        TickType::SettleInterval,
                        Decimal::from(3_600_000_000_000_i64),
                    ),
                    (
                        TickType::SettleTimeNext,
                        Decimal::from(observed + 3_600_000_000_000),
                    ),
                ],
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let read_state = CoreReadState {
        market_queries: None,
        catalog,
        market_store,
        ticks,
        tokens: tokens.clone(),
    };
    let app = router(read_state.clone());
    let read_catalog = Some(catalog_token.token.as_str());
    let read_markets = Some(markets_token.token.as_str());
    let specs = format!("/markets/specs?symbol={CONTRACT}&symbol={SPOT}");
    let funding = format!("/markets/funding?symbol={CONTRACT}&symbol={SPOT}");
    let snapshot = format!("/markets/snapshot?symbol={CONTRACT}&symbol={SPOT}");

    for path in ["/catalog", "/catalog/groups", &specs] {
        assert_eq!(
            request(&app, path, read_markets).await.0,
            StatusCode::FORBIDDEN
        );
    }
    for path in [&funding, &snapshot] {
        assert_eq!(
            request(&app, path, read_catalog).await.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(&app, "/catalog", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&app, "/catalog", Some("invalid")).await.0,
        StatusCode::UNAUTHORIZED
    );

    for (path, item_path) in [
        ("/catalog", "/items/0"),
        ("/catalog/groups", "/items/0/members/0"),
    ] {
        let (status, first) = request(&app, &format!("{path}?q=btc&limit=1"), read_catalog).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["total"], 2);
        assert_eq!(first.pointer(item_path).unwrap()["symbol"], SPOT);
        let cursor = first["cursor"].as_str().unwrap();
        let (status, second) = request(
            &app,
            &format!("{path}?q=btc&limit=1&cursor={cursor}"),
            read_catalog,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(second["version"], first["version"]);
        assert!(second["cursor"].is_null());
        let contract = second.pointer(item_path).unwrap();
        assert_eq!(contract["symbol"], CONTRACT);
        assert_eq!(contract["trading_status"], "trading");
        assert_eq!(contract["group"]["underlying"], "coin");
        assert_eq!(contract["group"]["name"], "BTC");
    }
    let (status, filtered) =
        request(&app, "/catalog?venue=okx&market_type=spot", read_catalog).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filtered["total"], 1);

    let (status, specs) = request(&app, &specs, read_catalog).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(specs["items"][0]["data"]["price_tick"], "0.1");
    assert_eq!(specs["items"][0]["data"]["quantity_step"], "0.001");
    assert_eq!(specs["items"][0]["data"]["min_quantity"], "0.002");
    assert_eq!(specs["items"][1]["status"], "unavailable");

    let (status, funding) = request(&app, &funding, read_markets).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(funding["items"][0]["data"]["rate"], "0.0001");
    assert_eq!(funding["items"][0]["data"]["interval_ns"], "3600000000000");
    assert_eq!(
        funding["items"][0]["data"]["next_settlement_ns"],
        (observed + 3_600_000_000_000).to_string()
    );
    assert_eq!(funding["items"][0]["data"]["observed_at_ns"], observed + 1);
    assert_eq!(funding["items"][1]["status"], "not_applicable");

    let (status, quotes) = request(&app, &snapshot, read_markets).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quotes["items"][0]["status"], "stale");
    assert_eq!(
        quotes["items"][0]["data"],
        serde_json::json!({
            "bid_price": "100", "bid_size": "1", "ask_price": "101", "ask_size": "2",
            "source_at_ns": observed, "received_at_ns": observed + 50, "source_sequence": 42
        })
    );
    assert_eq!(quotes["items"][1]["status"], "unavailable");
    assert!(quotes["items"][1]["data"].is_null());

    let pair = read_pair_quotes(
        &read_state,
        Some(&format!("symbol={CONTRACT}&symbol={SPOT}")),
    )
    .await
    .unwrap();
    let pair = serde_json::to_value(pair).unwrap();
    assert_eq!(pair["bbo"], quotes["items"]);
    assert_eq!(pair["funding"], funding["items"]);
    for query in [
        format!("symbol={CONTRACT}"),
        format!("symbol={CONTRACT}&symbol={CONTRACT}"),
        format!("symbol={CONTRACT}&symbol={SPOT}&symbol={SPOT}"),
        format!("symbol={CONTRACT}&symbol={SPOT}&other=1"),
    ] {
        assert!(read_pair_quotes(&read_state, Some(&query)).await.is_err());
    }

    for query in [
        "",
        "?symbol=malformed",
        &format!("?{}", vec![format!("symbol={SPOT}"); 65].join("&")),
    ] {
        assert_eq!(
            request(&app, &format!("/markets/snapshot{query}"), read_markets)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let (status, body) = request(
        &app,
        &format!("{snapshot}&symbol=okx:swap:UNKNOWN"),
        read_markets,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.get("items").is_none());
    tokens.revoke(&markets_token.item.id).await.unwrap();
    assert_eq!(
        request(&app, &snapshot, read_markets).await.0,
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(*pipelines.0.lock().unwrap(), subscriptions);
    assert!(changes.subscribe(contract.pair_id()).await.is_some());
    assert!(changes.subscribe(spot.pair_id()).await.is_none());
}

#[tokio::test]
async fn control_pair_quotes_require_a_session_and_reject_bearer() {
    let directory = std::env::temp_dir().join(format!(
        "arbitern-pair-quotes-{}",
        crate::random_resource_id().unwrap()
    ));
    let auth = Arc::new(crate::AuthService::load(&directory).unwrap());
    let (secret, _) = auth.begin_totp_setup().await.unwrap();
    let secret = base32::decode(base32::Alphabet::Rfc4648 { padding: false }, &secret).unwrap();
    let session = auth
        .confirm_totp_setup(&crate::auth::current_totp_code(&secret))
        .await
        .unwrap();
    let catalog = Arc::new(PairCatalogStore::new());
    catalog
        .seed([
            PairCatalogEntry::new(Venue::Okx, MarketType::Swap, "BTC-USDT-SWAP", "BTC", "USDT"),
            PairCatalogEntry::new(Venue::Okx, MarketType::Spot, "BTC-USDT", "BTC", "USDT"),
        ])
        .await;
    let ticks = Arc::new(TickStore::new());
    let markets = Arc::new(MarketStore::new());
    let subscriptions = Arc::new(
        SubscriptionRegistry::new(
            [(Venue::Okx, MarketType::Swap)],
            Arc::new(PipelineFixture::default()),
            ticks.clone(),
            Arc::new(MarketChangeHub::new()),
            markets.clone(),
        )
        .unwrap(),
    );
    let tokens = crate::test_support::access_token_service();
    let issued = tokens
        .issue(
            "market fixture".into(),
            [AccessTokenScope::ReadMarkets].into(),
            1,
        )
        .await
        .unwrap();
    let (app, accounts) = crate::test_control_router::build(
        &directory,
        auth,
        catalog,
        ticks,
        markets,
        subscriptions,
        crate::test_control_router::RouterFixtureControl {
            reset: Arc::default(),
            access_tokens: tokens,
            control_state: crate::test_support::control_state(),
            event_stream: None,
            shutdown: tokio_util::sync::CancellationToken::new(),
        },
    );
    let uri = format!("/api/v1/markets/pair-quotes?symbol={CONTRACT}&symbol={SPOT}");
    let cookie = format!("arbitern_session={}", session.session_token);
    let bearer = format!("Bearer {}", issued.token);
    let response = app
        .clone()
        .oneshot(
            Request::get(&uri)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let quotes: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        quotes,
        serde_json::json!({
            "bbo": [
                {"symbol": CONTRACT, "status": "unavailable", "data": null},
                {"symbol": SPOT, "status": "unavailable", "data": null}
            ],
            "funding": [
                {"symbol": CONTRACT, "status": "unavailable", "data": null},
                {"symbol": SPOT, "status": "not_applicable", "data": null}
            ]
        })
    );
    for request in [
        Request::get(&uri),
        Request::get(&uri).header(header::AUTHORIZATION, &bearer),
        Request::get(&uri)
            .header(header::COOKIE, &cookie)
            .header(header::AUTHORIZATION, &bearer),
    ] {
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    drop(app);
    accounts.join().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[path = "core_market_stream_tests.rs"]
mod streams;
