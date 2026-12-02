//! 驗證 Core 卡片路由對真實 SQLite 回執與設定版本的映射。
//! 使用離線控制路由與空行情來源，不啟動下單 Worker 或訪問交易所。

use super::*;
use crate::{AuthService, MarketChangeHub, MarketStore, PairCatalogStore, TickStore};
use adapter_sqlite::SqlitePersistenceAdapter;
use arb_domain::{
    AccessTokenGrant, CardRebalanceMode, Hedging, HedgingExecutionSettings, HedgingLeg,
    HedgingRecord, HedgingStatus, MANUAL_STRATEGY_ID, MarketType, StoredHedging, Venue,
};
use arb_engine_core::SubscriptionRegistry;
use arb_ports::{ControlStatePort, MarketPipelineControl, MarketRoute};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use rust_decimal::Decimal;
use std::collections::HashSet;
use tower::ServiceExt;

const CARD: &str = "/api/core/v1/cards/card";
const COMMANDS: &str = "/api/core/v1/cards/card/commands";

struct NoPipelines;

#[async_trait::async_trait]
impl MarketPipelineControl for NoPipelines {
    fn supports(&self, _: MarketRoute) -> bool {
        false
    }

    async fn reconcile(
        &self,
        _: MarketRoute,
        _: HashSet<arb_domain::Subscription>,
    ) -> anyhow::Result<()> {
        unreachable!()
    }
}

fn post_command(token: &str, action: CardCommand, tag: &str, key: &str) -> Request<Body> {
    Request::post(COMMANDS)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::IF_MATCH, tag)
        .header("idempotency-key", key)
        .body(Body::from(serde_json::to_vec(&action).unwrap()))
        .unwrap()
}

async fn body(response: Response) -> serde_json::Value {
    let bytes = to_bytes(response.into_body(), 4_096).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn error(response: Response, status: StatusCode, code: &str) {
    assert_eq!(response.status(), status);
    assert_eq!(body(response).await["error"]["code"], code);
}

fn record() -> HedgingRecord {
    let leg = |instrument: &str| HedgingLeg {
        venue: Venue::Okx,
        market_type: MarketType::Swap,
        instrument: instrument.into(),
        account_id: "account".into(),
    };
    HedgingRecord {
        state: StoredHedging {
            hedging: Hedging {
                id: "card".into(),
                long: leg("BTC-USDT-SWAP"),
                short: leg("BTC-USDC-SWAP"),
                scale: Decimal::ONE,
                quantity: Decimal::TWO,
                status: HedgingStatus::Disabled,
                strategy: MANUAL_STRATEGY_ID.into(),
                params: vec![Some(Decimal::ONE)],
                position_ladder: None,
                created_at_ns: 1,
            },
            display_name: "card".into(),
            keyword: "card".into(),
            written_notional: None,
        },
        execution: HedgingExecutionSettings::default(),
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn card_commands_enforce_grants_and_replay_persisted_outcomes() {
    let directory = std::env::temp_dir().join(format!(
        "arbitern-card-commands-{}",
        random_resource_id().unwrap()
    ));
    let auth = Arc::new(AuthService::load(&directory).unwrap());
    let database =
        Arc::new(SqlitePersistenceAdapter::open(directory.join("commands.sqlite3")).unwrap());
    database.insert_hedging(record()).await.unwrap();

    let tokens = crate::test_support::access_token_service();
    let read = tokens
        .issue_with_grants(
            "reader".into(),
            [AccessTokenScope::ReadCards, AccessTokenScope::CommandCards].into(),
            AccessTokenGrant {
                card_ids: ["card".into()].into(),
                ..Default::default()
            },
            1,
        )
        .await
        .unwrap();
    let commands = tokens
        .issue_with_grants(
            "commands".into(),
            [AccessTokenScope::ReadCards, AccessTokenScope::CommandCards].into(),
            AccessTokenGrant {
                command_card_ids: ["card".into()].into(),
                ..Default::default()
            },
            1,
        )
        .await
        .unwrap();
    let ticks = Arc::new(TickStore::new());
    let markets = Arc::new(MarketStore::new());
    let subscriptions = Arc::new(
        SubscriptionRegistry::new(
            [],
            Arc::new(NoPipelines),
            ticks.clone(),
            Arc::new(MarketChangeHub::new()),
            markets.clone(),
        )
        .unwrap(),
    );
    let (router, accounts) = crate::test_control_router::build(
        &directory,
        auth,
        Arc::new(PairCatalogStore::new()),
        ticks,
        markets,
        subscriptions,
        (tokens.clone(), database.clone()),
    );
    let send = |request| async { router.clone().oneshot(request).await.unwrap() };
    let get_card = |token: &str| {
        Request::get(CARD)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };

    error(
        send(get_card(&commands.token)).await,
        StatusCode::FORBIDDEN,
        "card_not_granted",
    )
    .await;
    let response = send(get_card(&read.token)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let first_tag = response.headers()[header::ETAG]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(body(response).await["quantity"], "2");
    error(
        send(post_command(
            &read.token,
            CardCommand::Close {},
            &first_tag,
            "key",
        ))
        .await,
        StatusCode::FORBIDDEN,
        "card_not_granted",
    )
    .await;

    let action = CardCommand::Rebalance {
        mode: CardRebalanceMode::Reduce,
    };
    let now_ms = unix_timestamp_ns().unwrap() / 1_000_000;
    let interrupted = database
        .accept_card_command(CardCommandRequest {
            token_id: commands.item.id.clone(),
            key: "interrupted".into(),
            fingerprint: command_fingerprint("card", action, &first_tag).unwrap(),
            command_id: "interrupted".into(),
            card_id: "card".into(),
            action,
            expected_revision: 0,
            now_ms,
        })
        .await
        .unwrap();
    assert!(interrupted.pending);
    error(
        send(post_command(
            &commands.token,
            action,
            &first_tag,
            "interrupted",
        ))
        .await,
        StatusCode::CONFLICT,
        "command_outcome_unknown",
    )
    .await;
    error(
        send(post_command(
            &commands.token,
            CardCommand::Close {},
            &first_tag,
            "stale",
        ))
        .await,
        StatusCode::PRECONDITION_FAILED,
        "stale_card_settings",
    )
    .await;

    let tag = settings_etag("card", interrupted.revision);
    let mut missing = post_command(&commands.token, CardCommand::Close {}, &tag, "key");
    missing.headers_mut().remove(header::IF_MATCH);
    error(
        send(missing).await,
        StatusCode::PRECONDITION_REQUIRED,
        "if_match_required",
    )
    .await;
    let close = || post_command(&commands.token, CardCommand::Close {}, &tag, "key");
    let (first, retry) = tokio::join!(send(close()), send(close()));
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    assert_eq!(retry.status(), StatusCode::ACCEPTED);
    let closing_tag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(closing_tag, retry.headers()[header::ETAG]);
    assert_eq!(body(first).await, body(retry).await);
    error(
        send(post_command(
            &commands.token,
            CardCommand::Disable {},
            &tag,
            "key",
        ))
        .await,
        StatusCode::CONFLICT,
        "idempotency_key_reused",
    )
    .await;
    error(
        send(post_command(
            &commands.token,
            action,
            &closing_tag,
            "new-key",
        ))
        .await,
        StatusCode::CONFLICT,
        "card_closing",
    )
    .await;
    let response = send(get_card(&read.token)).await;
    assert_eq!(
        body(response).await,
        json!({
            "id": "card", "status": "reduce-only", "quantity": "0", "closing": true, "stopped": false
        })
    );

    tokens.revoke(&commands.item.id).await.unwrap();
    error(
        send(close()).await,
        StatusCode::UNAUTHORIZED,
        "invalid_bearer",
    )
    .await;
    accounts.join().await.unwrap();
    drop(router);
    std::fs::remove_dir_all(directory).unwrap();
}
