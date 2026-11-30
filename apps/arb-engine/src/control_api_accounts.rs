//! 账户控制面 DTO、arbitern 账户兼容映射和账户生命周期 Handler。
//!
//! 接收账户配置/查询请求，验证失败也加密保存凭据并返回诊断，只有验证成功才启动产品运行时；交易所能力发现委托
//! `account_discovery`，本模块不实现私有流协议、仓位收敛或下单执行。

use super::{
    ACCOUNT_CREATE_WALLET_EQUITY_TIMEOUT, AccountBalance, AccountDataError, AccountDiscovery,
    AccountOrderUpdate, AccountPosition, AccountRuntimeView, AccountScope, AccountSecrets,
    AccountVerificationStatus, AccountVerifier, AccountView, AccountWalletEquityKind,
    AccountWalletProfile, ApiError, ControlApiState, Decimal, Deserialize, HashSet, IntoResponse,
    Json, JsonRejection, MarketType, NewAccount, Path, Query, ResourceItems, Result,
    SUPPORTED_ACCOUNT_ROUTES, Serialize, State, StatusCode, Venue, arbitern_formula_market_id,
    arbitern_formula_market_route, control_json, discover_account_routes, join_all,
    map_account_discovery_error, normalized_decimal_json, now_rfc3339,
    validate_supported_account_routes,
};

#[derive(Debug, Clone, Serialize)]
pub(super) struct AccountRouteView {
    venue: Venue,
    market_type: MarketType,
    credential_profile: &'static str,
}

impl From<crate::account_verifier::SupportedAccountRoute> for AccountRouteView {
    fn from(route: crate::account_verifier::SupportedAccountRoute) -> Self {
        Self {
            venue: route.venue,
            market_type: route.market_type,
            credential_profile: route.credential_profile.as_str(),
        }
    }
}

pub(super) async fn create_account(
    State(state): State<ControlApiState>,
    payload: Result<Json<CreateAccountRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    // 发现成功后按 Venue 启用产品；失败仍保存凭据和诊断，但不启动账户运行时。
    let Json(request) = payload
        .map_err(|_| ApiError::bad_request("invalid_json", "账户请求格式无效，请检查字段和值。"))?;
    // arbitern 已把 gate-crossex 合并进 Gate；旧客户端仍传旧 Venue 时在边界归一化，
    // 不再创建第二个逻辑账户。
    let venue = if request.venue == Venue::GateCrossEx {
        Venue::Gate
    } else {
        request.venue
    };
    let account = NewAccount {
        venue,
        enabled_markets: request.enabled_markets,
        disabled: request.disabled,
        exchange_account_id: String::new(),
        alias: request.alias,
        secrets: AccountSecrets {
            api_key: request.api_key,
            api_secret: request.api_secret,
            passphrase: request.passphrase,
            futures_api_key: request.futures_api_key,
            futures_api_secret: request.futures_api_secret,
        },
    };
    account.validate_identity().map_err(|_| {
        ApiError::bad_request(
            "invalid_account_input",
            "账户名称不能为空、不能有首尾空格且最长 64 字符；凭据不能为空。",
        )
    })?;
    let outcome = create_account_inner(&state, account).await?;
    Ok((StatusCode::CREATED, Json(outcome.view)))
}

pub(super) async fn create_arbitern_account(
    State(state): State<ControlApiState>,
    payload: Result<Json<ArbiternCreateAccountRequest>, JsonRejection>,
) -> Result<Json<ArbiternCreateAccountResponse>, ApiError> {
    let Json(request) = control_json(payload, "账户")?;
    let account = request.into_new_account()?;
    let outcome = create_account_inner(&state, account).await?;
    Ok(Json(ArbiternCreateAccountResponse {
        id: outcome.resource_id,
        created: outcome.created,
        wallets: outcome.wallets,
    }))
}

pub(super) struct AccountCreateOutcome {
    view: AccountControlView,
    resource_id: String,
    created: bool,
    wallets: Vec<ArbiternAccountWalletWithEquity>,
}

pub(super) async fn create_account_inner(
    state: &ControlApiState,
    mut account: NewAccount,
) -> Result<AccountCreateOutcome, ApiError> {
    validate_supported_account_routes(account.venue, &account.enabled_markets)?;
    // 先尝试发现真实身份和权限；失败只影响可用性，不再阻止用户保存凭据排障。
    let original_account = account.clone();
    let discovery = match discover_creation_routes(&state.verifier, &mut account).await {
        Ok(discovery) => discovery,
        Err(error) => return save_unverified_account(state, original_account, error).await,
    };
    let wallet_plans =
        arbitern_account_wallets_for(account.venue, &discovery.markets, discovery.wallet_profile);
    let wallet_route = account.route(
        account
            .enabled_markets
            .first()
            .copied()
            .unwrap_or(MarketType::Spot),
    );
    // 与 arbitern 相同，钱包净值发生在重复账户/别名检查之前；每个钱包独立 5 秒超时，
    // 任何失败都只把该项变为 null，不会把已经验证成功的账户身份判成失败。
    let wallets = arbitern_wallet_equities_for_create(
        &state.verifier,
        &wallet_route,
        discovery.wallet_profile,
        wallet_plans,
    )
    .await;
    let exchange_account_id = account.exchange_account_id.clone();
    let accounts = state.accounts.list().await;
    if accounts.iter().any(|stored| {
        stored.alias == account.alias
            || (stored.venue == account.venue
                && stored.exchange_account_id == account.exchange_account_id)
    }) {
        return Err(ApiError::conflict(
            "account_alias_taken",
            "该账户名称已经被使用，请换一个名称。",
        ));
    }
    let runtime_account = account.clone();
    let view = match state
        .accounts
        .add_verified_with_available(
            account,
            discovery.markets.clone(),
            now_rfc3339().map_err(ApiError::internal)?,
            discovery.wallet_profile,
            discovery.funds_permission_enabled,
        )
        .await
    {
        Ok(view) => view,
        Err(error) => {
            // arbitern 的 INSERT 使用 onConflictDoNothing；只有前置检查与写入之间出现同一
            // `(id, venue)` 竞态时返回 created:false。并发 alias 冲突仍是显式冲突。
            let accounts = state.accounts.list().await;
            if let Some(view) = accounts.iter().find(|stored| {
                stored.venue == runtime_account.venue
                    && stored.exchange_account_id == exchange_account_id
            }) {
                return Ok(AccountCreateOutcome {
                    view: AccountControlView {
                        account: view.clone(),
                        runtime: state.account_runtimes.status(&view.id).await,
                        discovery_error: state.account_runtimes.discovery_failure(&view.id).await,
                    },
                    resource_id: exchange_account_id,
                    created: false,
                    wallets,
                });
            }
            if accounts
                .iter()
                .any(|stored| stored.alias == runtime_account.alias)
            {
                return Err(ApiError::conflict(
                    "account_alias_taken",
                    "该账户名称已经被使用，请换一个名称。",
                ));
            }
            return Err(ApiError::internal(error));
        }
    };
    if !runtime_account.disabled {
        state
            .account_runtimes
            .register(view.id.clone(), runtime_account, discovery.wallet_profile)
            .await
            .map_err(ApiError::internal)?;
    }
    state
        .projection
        .set_account_count(state.accounts.len().await)
        .await;
    let runtime = state.account_runtimes.status(&view.id).await;
    Ok(AccountCreateOutcome {
        view: AccountControlView {
            account: view,
            runtime,
            discovery_error: None,
        },
        resource_id: exchange_account_id,
        created: true,
        wallets,
    })
}

async fn save_unverified_account(
    state: &ControlApiState,
    account: NewAccount,
    error: ApiError,
) -> Result<AccountCreateOutcome, ApiError> {
    let alias = account.alias.clone();
    let view = match state.accounts.add_unverified(account).await {
        Ok(view) => view,
        Err(error) => {
            if state
                .accounts
                .list()
                .await
                .iter()
                .any(|stored| stored.alias == alias)
            {
                return Err(ApiError::conflict(
                    "account_alias_taken",
                    "该账户名称已经被使用，请换一个名称。",
                ));
            }
            return Err(ApiError::internal(error));
        }
    };
    let reason = format!("{} ({})", error.message, error.code);
    state
        .account_runtimes
        .record_discovery_failure(view.id.clone(), reason.clone())
        .await;
    state
        .projection
        .set_account_count(state.accounts.len().await)
        .await;
    Ok(AccountCreateOutcome {
        resource_id: view.resource_id().to_owned(),
        view: AccountControlView {
            account: view,
            runtime: None,
            discovery_error: Some(reason),
        },
        created: true,
        wallets: Vec::new(),
    })
}

pub(super) fn initially_enabled_account_markets(
    venue: Venue,
    requested: Vec<MarketType>,
    discovered: &[MarketType],
) -> Vec<MarketType> {
    // Hyperliquid 的 create 只发现 API Wallet 可交易的产品。没有显式选择时保持账户
    // Ready 但不启动账户快照/私有流；用户之后可在账户设置中从 availableMarkets 启用。
    if venue == Venue::Hyperliquid {
        requested
    } else {
        discovered.to_vec()
    }
}

pub(crate) fn rediscovered_account_markets(
    venue: Venue,
    previous_exchange_id: &str,
    requested: Vec<MarketType>,
    discovered: &[MarketType],
) -> Vec<MarketType> {
    // 旧记录保留既有迁移语义；新失败记录首次验证成功时采用对应 Venue 的创建规则。
    if previous_exchange_id.is_empty() {
        initially_enabled_account_markets(venue, requested, discovered)
    } else {
        discovered.to_vec()
    }
}

pub(super) async fn discover_creation_routes(
    verifier: &AccountVerifier,
    account: &mut NewAccount,
) -> Result<AccountDiscovery, ApiError> {
    let requested = account.enabled_markets.clone();
    let discovery = discover_account_routes(verifier, account).await?;
    account.enabled_markets =
        initially_enabled_account_markets(account.venue, requested, &discovery.markets);
    Ok(discovery)
}

pub(super) async fn update_arbitern_account(
    State(state): State<ControlApiState>,
    Path(exchange_account_id): Path<String>,
    payload: Result<Json<ArbiternUpdateAccountRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "账户更新")?;
    let enabled_markets = request
        .enabled_markets
        .into_iter()
        .map(|market| arbitern_account_market_route(&market, request.venue))
        .collect::<Result<Vec<_>, _>>()?;
    let Some(id) = resolve_store_account_id(&state, &exchange_account_id, request.venue).await
    else {
        // arbitern 对不存在的账户执行 update 是无副作用成功。
        return Ok(StatusCode::NO_CONTENT);
    };
    if state
        .accounts
        .list()
        .await
        .into_iter()
        .any(|account| account.id != id && account.alias == request.alias)
    {
        return Err(ApiError::conflict(
            "account_alias_taken",
            "该账户名称已经被使用，请换一个名称。",
        ));
    }
    update_account_inner(
        &state,
        &id,
        UpdateAccountRequest {
            alias: request.alias,
            enabled_markets,
            disabled: request.disabled,
        },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn delete_arbitern_account(
    State(state): State<ControlApiState>,
    Path(exchange_account_id): Path<String>,
    Query(query): Query<ArbiternAccountIdentityQuery>,
) -> Result<StatusCode, ApiError> {
    let Some(id) = resolve_store_account_id(&state, &exchange_account_id, query.venue).await else {
        // arbitern 对不存在的账户执行 delete 是无副作用成功。
        return Ok(StatusCode::NO_CONTENT);
    };
    delete_account_inner(&state, &id).await
}

pub(super) async fn refresh_arbitern_account(
    State(state): State<ControlApiState>,
    Path(exchange_account_id): Path<String>,
    Query(query): Query<ArbiternAccountIdentityQuery>,
) -> Result<Json<AccountControlView>, ApiError> {
    let id = resolve_store_account_id(&state, &exchange_account_id, query.venue)
        .await
        .ok_or_else(|| ApiError::not_found("account_not_found", "账户不存在。"))?;
    refresh_account_discovery_inner(&state, &id).await.map(Json)
}

pub(super) async fn refresh_account_discovery_inner(
    state: &ControlApiState,
    id: &str,
) -> Result<AccountControlView, ApiError> {
    // 显式刷新只在发现成功后替换持久能力和产品运行时；临时网络失败不能拆掉仍然健康的
    // Supervisor，也不能清空上一次成功发现的产品集合。
    let stored = state
        .accounts
        .list()
        .await
        .into_iter()
        .find(|account| account.id == id)
        .ok_or_else(|| ApiError::not_found("account_not_found", "账户不存在。"))?;
    let had_runtime = state.account_runtimes.status(id).await.is_some();
    let mut runtime_account = state
        .accounts
        .runtime_account(id)
        .await
        .map_err(|_| ApiError::not_found("account_not_found", "账户不存在。"))?;
    let discovery = match discover_account_routes(&state.verifier, &mut runtime_account).await {
        Ok(discovery) => discovery,
        Err(error) => {
            if !had_runtime {
                state
                    .account_runtimes
                    .record_discovery_failure(
                        id.to_owned(),
                        format!("{} ({})", error.message, error.code),
                    )
                    .await;
            }
            return Err(error);
        }
    };
    let verified_at = now_rfc3339().map_err(ApiError::internal)?;
    let view = if stored.verification_status == AccountVerificationStatus::Verified {
        if runtime_account.exchange_account_id != stored.exchange_account_id {
            let reason =
                "交易所当前返回了另一个账户 ID；为防止把凭据绑定到错误账户，现有账户运行时已停止。";
            state
                .account_runtimes
                .stop(id)
                .await
                .map_err(ApiError::internal)?;
            state
                .account_runtimes
                .record_discovery_failure(id.to_owned(), reason.into())
                .await;
            return Err(ApiError::conflict("account_identity_changed", reason));
        }
        state
            .accounts
            .refresh_discovery(
                id,
                &stored.exchange_account_id,
                discovery.markets,
                discovery.wallet_profile,
                verified_at,
                discovery.funds_permission_enabled,
            )
            .await
            .map_err(ApiError::internal)?
    } else {
        runtime_account.enabled_markets = rediscovered_account_markets(
            runtime_account.venue,
            &stored.exchange_account_id,
            runtime_account.enabled_markets.clone(),
            &discovery.markets,
        );
        state
            .accounts
            .replace_discovered_identity(
                id,
                runtime_account,
                discovery.markets,
                verified_at,
                discovery.wallet_profile,
                discovery.funds_permission_enabled,
            )
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| {
                ApiError::conflict(
                    "account_identity_conflict",
                    "重新发现的交易所账户已经存在，请保留已验证记录并删除这条重复记录。",
                )
            })?
    };

    restart_refreshed_account_runtime(state, id, view).await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArbiternReplaceCredentialRequest {
    credential: ArbiternCredential,
}

/// 更换 API 密钥：先用新凭据重新发现账户身份与产品，确认仍是同一个交易所账户后才替换密文，
/// 再按刷新流程重建产品运行时。新凭据验证失败或属于另一个账户时，原凭据与运行时都不变。
pub(super) async fn replace_arbitern_account_credential(
    State(state): State<ControlApiState>,
    Path(exchange_account_id): Path<String>,
    Query(query): Query<ArbiternAccountIdentityQuery>,
    payload: Result<Json<ArbiternReplaceCredentialRequest>, JsonRejection>,
) -> Result<Json<AccountControlView>, ApiError> {
    let Json(request) = control_json(payload, "账户凭据")?;
    let id = resolve_store_account_id(&state, &exchange_account_id, query.venue)
        .await
        .ok_or_else(|| ApiError::not_found("account_not_found", "账户不存在。"))?;
    let stored = state
        .accounts
        .list()
        .await
        .into_iter()
        .find(|account| account.id == id)
        .ok_or_else(|| ApiError::not_found("account_not_found", "账户不存在。"))?;
    let (venue, secrets) = request.credential.into_secrets();
    if venue != stored.venue {
        return Err(ApiError::bad_request(
            "invalid_account_input",
            "新凭据必须属于同一个交易所。",
        ));
    }
    let mut candidate = state
        .accounts
        .runtime_account(&id)
        .await
        .map_err(|_| ApiError::not_found("account_not_found", "账户不存在。"))?;
    candidate.secrets = secrets;
    candidate.validate_identity().map_err(|_| {
        ApiError::bad_request(
            "invalid_account_input",
            "请填写各项凭据且不要超过长度限制。",
        )
    })?;
    let previous_exchange_id = candidate.exchange_account_id.clone();
    let discovery = discover_account_routes(&state.verifier, &mut candidate).await?;
    if !previous_exchange_id.is_empty() && candidate.exchange_account_id != previous_exchange_id {
        return Err(ApiError::conflict(
            "account_identity_changed",
            "新密钥属于另一个交易所账户；请为那个账户单独添加，原账户的凭据保持不变。",
        ));
    }
    candidate.enabled_markets = if previous_exchange_id.is_empty() {
        rediscovered_account_markets(
            venue,
            &previous_exchange_id,
            candidate.enabled_markets,
            &discovery.markets,
        )
    } else {
        candidate
            .enabled_markets
            .into_iter()
            .filter(|market| discovery.markets.contains(market))
            .collect()
    };
    let verified_at = now_rfc3339().map_err(ApiError::internal)?;
    let view = state
        .accounts
        .replace_discovered_identity(
            &id,
            candidate,
            discovery.markets,
            verified_at,
            discovery.wallet_profile,
            discovery.funds_permission_enabled,
        )
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::conflict(
                "account_identity_conflict",
                "新密钥对应的交易所账户已经添加过，请删除重复记录后再更换。",
            )
        })?;
    restart_refreshed_account_runtime(&state, &id, view)
        .await
        .map(Json)
}

pub(super) async fn restart_refreshed_account_runtime(
    state: &ControlApiState,
    previous_id: &str,
    view: AccountView,
) -> Result<AccountControlView, ApiError> {
    let account = state
        .accounts
        .runtime_account(&view.id)
        .await
        .map_err(ApiError::internal)?;
    if view.id != previous_id {
        state
            .account_runtimes
            .stop(previous_id)
            .await
            .map_err(ApiError::internal)?;
    }
    if account.disabled {
        state
            .account_runtimes
            .stop(&view.id)
            .await
            .map_err(ApiError::internal)?;
    } else if state.account_runtimes.status(&view.id).await.is_some() {
        state
            .account_runtimes
            .replace(view.id.clone(), account, view.wallet_profile)
            .await
            .map_err(ApiError::internal)?;
    } else {
        state
            .account_runtimes
            .register(view.id.clone(), account, view.wallet_profile)
            .await
            .map_err(ApiError::internal)?;
    }

    Ok(AccountControlView {
        runtime: state.account_runtimes.status(&view.id).await,
        discovery_error: state.account_runtimes.discovery_failure(&view.id).await,
        account: view,
    })
}

pub(super) async fn update_account(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateAccountRequest>, JsonRejection>,
) -> Result<Json<AccountControlView>, ApiError> {
    // 与 arbitern 一致，更新只改变逻辑账户的启用产品和 disabled 标志；产品是否当前可用
    // 由替换后的运行时快照/私有流状态报告，不在保存按钮上重复做全有或全无验证。
    let Json(request) =
        payload.map_err(|_| ApiError::bad_request("invalid_json", "账户更新请求格式无效。"))?;
    let view = update_account_inner(&state, &id, request).await?;
    Ok(Json(view))
}

pub(super) async fn update_account_inner(
    state: &ControlApiState,
    id: &str,
    request: UpdateAccountRequest,
) -> Result<AccountControlView, ApiError> {
    let stored_view = state
        .accounts
        .list()
        .await
        .into_iter()
        .find(|account| account.id == id)
        .ok_or_else(|| ApiError::not_found("account_not_found", "账户不存在。"))?;
    if stored_view.verification_status != AccountVerificationStatus::Verified {
        return Err(ApiError::conflict(
            "account_identity_pending",
            "账户尚未验证成功，请先重新拉取账户信息，或删除后使用正确凭据重新添加。",
        ));
    }
    let account = state
        .accounts
        .runtime_account(id)
        .await
        .map_err(|_| ApiError::not_found("account_not_found", "账户不存在。"))?;
    validate_supported_account_routes(account.venue, &request.enabled_markets)?;
    let had_runtime = state.account_runtimes.status(id).await.is_some();
    let view = state
        .accounts
        .update_verified(id, request.alias, request.enabled_markets, request.disabled)
        .await
        .map_err(ApiError::internal)?;
    let runtime_account = state
        .accounts
        .runtime_account(id)
        .await
        .map_err(ApiError::internal)?;
    if runtime_account.disabled {
        // arbitern disabled 分支只拆除实例，不保留空的 Ready/Starting 占位。
        state
            .account_runtimes
            .stop(id)
            .await
            .map_err(ApiError::internal)?;
    } else if had_runtime {
        // 只按持久化的账户模式和新 enabledMarkets 重建产品 fan-out，不重复发现稳定权限。
        state
            .account_runtimes
            .replace(id.to_owned(), runtime_account, view.wallet_profile)
            .await
            .map_err(ApiError::internal)?;
    } else {
        // 已验证账户重新启用时直接使用账户库中的稳定能力；只有“重新拉取账户信息”会更新它。
        state
            .account_runtimes
            .register(id.to_owned(), runtime_account, view.wallet_profile)
            .await
            .map_err(ApiError::internal)?;
    }
    let runtime = state.account_runtimes.status(id).await;
    let discovery_error = state.account_runtimes.discovery_failure(id).await;
    Ok(AccountControlView {
        account: view,
        runtime,
        discovery_error,
    })
}

pub(super) async fn delete_account(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    delete_account_inner(&state, &id).await
}

pub(super) async fn delete_account_inner(
    state: &ControlApiState,
    id: &str,
) -> Result<StatusCode, ApiError> {
    // 删除账户先移除加密记录，再停止该逻辑账户 fan-out 的所有 Supervisor；AccountMirror
    // 中的历史事实不由控制面删除，账本和 Episode 保持不可变。
    state
        .accounts
        .remove(id)
        .await
        .map_err(|_| ApiError::not_found("account_not_found", "账户不存在。"))?;
    state
        .account_runtimes
        .stop(id)
        .await
        .map_err(ApiError::internal)?;
    state
        .projection
        .set_account_count(state.accounts.len().await)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
/// 账户创建 DTO。客户端可不带产品列表，服务端会用交易所能力发现结果覆盖它。
pub(super) struct CreateAccountRequest {
    venue: Venue,
    #[serde(default)]
    enabled_markets: Vec<MarketType>,
    #[serde(default)]
    disabled: bool,
    #[serde(alias = "account_id")]
    alias: String,
    api_key: String,
    api_secret: String,
    #[serde(default)]
    passphrase: Option<String>,
    #[serde(default)]
    futures_api_key: Option<String>,
    #[serde(default)]
    futures_api_secret: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArbiternCreateAccountRequest {
    alias: String,
    credential: ArbiternCredential,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "venue", deny_unknown_fields)]
pub(super) enum ArbiternCredential {
    #[serde(rename = "binance")]
    Binance {
        #[serde(rename = "apiKey")]
        api_key: String,
        #[serde(rename = "apiSecret")]
        api_secret: String,
    },
    #[serde(rename = "okx")]
    Okx {
        #[serde(rename = "apiKey")]
        api_key: String,
        #[serde(rename = "apiSecret")]
        api_secret: String,
        passphrase: String,
    },
    #[serde(rename = "bybit")]
    Bybit {
        #[serde(rename = "apiKey")]
        api_key: String,
        #[serde(rename = "apiSecret")]
        api_secret: String,
    },
    #[serde(rename = "bitget")]
    Bitget {
        #[serde(rename = "apiKey")]
        api_key: String,
        #[serde(rename = "apiSecret")]
        api_secret: String,
        passphrase: String,
    },
    #[serde(rename = "gate")]
    Gate {
        #[serde(rename = "apiKey")]
        api_key: String,
        #[serde(rename = "apiSecret")]
        api_secret: String,
    },
    #[serde(rename = "hyperliquid")]
    Hyperliquid {
        #[serde(rename = "apiPrivateKey")]
        api_private_key: String,
        #[serde(rename = "subAccount", default)]
        sub_account: Option<String>,
    },
    #[serde(rename = "aster")]
    Aster {
        #[serde(rename = "apiPrivateKey")]
        api_private_key: String,
    },
    #[serde(rename = "kraken")]
    Kraken {
        #[serde(rename = "spotApiKey")]
        spot_api_key: String,
        #[serde(rename = "spotApiSecret")]
        spot_api_secret: String,
        #[serde(rename = "futuresApiKey")]
        futures_api_key: String,
        #[serde(rename = "futuresApiSecret")]
        futures_api_secret: String,
    },
}

impl ArbiternCreateAccountRequest {
    pub(super) fn into_new_account(self) -> Result<NewAccount, ApiError> {
        let (venue, secrets) = self.credential.into_secrets();
        let account = NewAccount {
            venue,
            enabled_markets: Vec::new(),
            disabled: false,
            exchange_account_id: String::new(),
            alias: self.alias,
            secrets,
        };
        account.validate_identity().map_err(|_| {
            ApiError::bad_request(
                "invalid_account_input",
                "账户名称不能为空、不能有首尾空格且最长 64 字符；请填写各项凭据且不要超过长度限制。",
            )
        })?;
        Ok(account)
    }
}

impl ArbiternCredential {
    fn into_secrets(self) -> (Venue, AccountSecrets) {
        // 字段必填和长度仍在存储边界检查；具体密钥格式、签名和权限失败交给发现诊断。
        match self {
            Self::Binance {
                api_key,
                api_secret,
            } => (Venue::Binance, standard_secrets(api_key, api_secret, None)),
            Self::Okx {
                api_key,
                api_secret,
                passphrase,
            } => (
                Venue::Okx,
                standard_secrets(api_key, api_secret, Some(passphrase)),
            ),
            Self::Bybit {
                api_key,
                api_secret,
            } => (Venue::Bybit, standard_secrets(api_key, api_secret, None)),
            Self::Bitget {
                api_key,
                api_secret,
                passphrase,
            } => (
                Venue::Bitget,
                standard_secrets(api_key, api_secret, Some(passphrase)),
            ),
            Self::Gate {
                api_key,
                api_secret,
            } => (Venue::Gate, standard_secrets(api_key, api_secret, None)),
            Self::Hyperliquid {
                api_private_key,
                sub_account,
            } => (
                Venue::Hyperliquid,
                standard_secrets(
                    sub_account
                        .map(|value| normalize_hyperliquid_account(&value).unwrap_or(value))
                        .unwrap_or_default(),
                    api_private_key,
                    None,
                ),
            ),
            Self::Aster { api_private_key } => (
                Venue::Aster,
                standard_secrets(String::new(), api_private_key, None),
            ),
            Self::Kraken {
                spot_api_key,
                spot_api_secret,
                futures_api_key,
                futures_api_secret,
            } => (
                Venue::Kraken,
                AccountSecrets {
                    api_key: spot_api_key,
                    api_secret: spot_api_secret,
                    passphrase: None,
                    futures_api_key: Some(futures_api_key),
                    futures_api_secret: Some(futures_api_secret),
                },
            ),
        }
    }
}

pub(super) fn standard_secrets(
    api_key: String,
    api_secret: String,
    passphrase: Option<String>,
) -> AccountSecrets {
    AccountSecrets {
        api_key,
        api_secret,
        passphrase,
        futures_api_key: None,
        futures_api_secret: None,
    }
}

pub(super) fn normalize_hyperliquid_account(value: &str) -> Option<String> {
    let address = value
        .strip_prefix("HL:")
        .or_else(|| value.strip_prefix("hl:"))
        .unwrap_or(value);
    (address.len() == 42
        && address.starts_with("0x")
        && address[2..].bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then(|| address.to_lowercase())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
/// 账户更新 DTO；凭据属于创建/加密存储边界，更新接口刻意不接受凭据字段。
pub(super) struct UpdateAccountRequest {
    alias: String,
    enabled_markets: Vec<MarketType>,
    disabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ArbiternUpdateAccountRequest {
    venue: Venue,
    alias: String,
    disabled: bool,
    enabled_markets: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArbiternAccountIdentityQuery {
    venue: Venue,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ArbiternAccountView {
    id: String,
    venue: Venue,
    alias: String,
    disabled: bool,
    pub(super) wallets: Vec<ArbiternAccountWallet>,
    enabled_markets: Vec<String>,
}

impl From<AccountView> for ArbiternAccountView {
    fn from(account: AccountView) -> Self {
        Self {
            id: account.resource_id().to_owned(),
            venue: account.venue,
            alias: account.alias.clone(),
            disabled: account.disabled,
            wallets: arbitern_account_wallets(&account),
            enabled_markets: account
                .enabled_markets
                .iter()
                .filter_map(|market| arbitern_formula_market_id(account.venue, *market))
                .map(str::to_owned)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ArbiternAccountWallet {
    pub(super) name: String,
    pub(super) markets: Vec<String>,
    #[serde(skip_serializing)]
    pub(super) equity_kind: AccountWalletEquityKind,
}

#[derive(Debug, Serialize)]
pub(super) struct ArbiternAccountWalletWithEquity {
    pub(super) name: String,
    pub(super) markets: Vec<String>,
    pub(super) equity: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub(super) struct ArbiternCreateAccountResponse {
    id: String,
    created: bool,
    wallets: Vec<ArbiternAccountWalletWithEquity>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArbiternAccountEquityRequest {
    id: String,
    venue: Venue,
}

#[derive(Debug, Serialize)]
pub(super) struct ArbiternAccountEquityResponse {
    items: Vec<ArbiternAccountWalletWithEquity>,
}

pub(super) async fn arbitern_wallet_equities_for_create(
    verifier: &AccountVerifier,
    account: &crate::account_store::RuntimeAccount,
    wallet_profile: AccountWalletProfile,
    wallets: Vec<ArbiternAccountWallet>,
) -> Vec<ArbiternAccountWalletWithEquity> {
    join_all(wallets.into_iter().map(|wallet| async move {
        let equity = tokio::time::timeout(
            ACCOUNT_CREATE_WALLET_EQUITY_TIMEOUT,
            verifier.wallet_equity(account, wallet_profile, wallet.equity_kind),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .map(normalized_decimal_json);
        ArbiternAccountWalletWithEquity {
            name: wallet.name,
            markets: wallet.markets,
            equity,
        }
    }))
    .await
}

pub(super) async fn arbitern_wallet_equities_strict(
    verifier: &AccountVerifier,
    account: &crate::account_store::RuntimeAccount,
    wallet_profile: AccountWalletProfile,
    wallets: Vec<ArbiternAccountWallet>,
) -> Result<Vec<ArbiternAccountWalletWithEquity>, AccountDataError> {
    let results = join_all(wallets.into_iter().map(|wallet| async move {
        verifier
            .wallet_equity(account, wallet_profile, wallet.equity_kind)
            .await
            .map(|equity| ArbiternAccountWalletWithEquity {
                name: wallet.name,
                markets: wallet.markets,
                equity: Some(normalized_decimal_json(equity)),
            })
    }))
    .await;
    results.into_iter().collect()
}

pub(super) async fn account_equity(
    State(state): State<ControlApiState>,
    payload: Result<Json<ArbiternAccountEquityRequest>, JsonRejection>,
) -> Result<Json<ArbiternAccountEquityResponse>, ApiError> {
    let Json(request) = control_json(payload, "账户净值")?;
    let account = state
        .accounts
        .list()
        .await
        .into_iter()
        .find(|account| account.venue == request.venue && account.resource_id() == request.id)
        .ok_or_else(|| ApiError::not_found("account_not_found", "账户不存在。"))?;
    let ready = !account.disabled
        && account.verification_status == AccountVerificationStatus::Verified
        && state.account_runtimes.status(&account.id).await.is_some()
        && state
            .account_runtimes
            .discovery_failure(&account.id)
            .await
            .is_none();
    if !ready {
        return Err(ApiError::conflict(
            "account_not_ready",
            "账户尚未完成 arbitern create() 初始化，暂时不能查询钱包净值。",
        ));
    }
    let runtime_account = state
        .accounts
        .runtime_account(&account.id)
        .await
        .map_err(ApiError::internal)?;
    let route = runtime_account.route(
        runtime_account
            .enabled_markets
            .first()
            .copied()
            .unwrap_or(MarketType::Spot),
    );
    let wallets = arbitern_account_wallets(&account);
    let items =
        arbitern_wallet_equities_strict(&state.verifier, &route, account.wallet_profile, wallets)
            .await
            .map_err(|error| map_account_discovery_error(account.venue, error))?;
    Ok(Json(ArbiternAccountEquityResponse { items }))
}

pub(super) fn arbitern_account_market_route(
    market: &str,
    venue: Venue,
) -> Result<MarketType, ApiError> {
    let (market_venue, market_type) = arbitern_formula_market_route(market)?;
    match (venue, market_venue, market_type) {
        (Venue::Gate, Venue::GateCrossEx, MarketType::Futures) => Ok(MarketType::CrossExFutures),
        (Venue::Gate, Venue::GateCrossEx, MarketType::Spot) => Ok(MarketType::CrossExSpot),
        (expected, actual, market_type) if expected == actual => Ok(market_type),
        _ => Err(ApiError::bad_request(
            "invalid_account_market",
            format!("enabledMarkets 含不属于该交易所的市场：{market}。"),
        )),
    }
}

pub(super) async fn resolve_store_account_id(
    state: &ControlApiState,
    exchange_account_id: &str,
    venue: Venue,
) -> Option<String> {
    state
        .accounts
        .list()
        .await
        .into_iter()
        .find(|account| account.venue == venue && account.resource_id() == exchange_account_id)
        .map(|account| account.id)
}

pub(super) fn arbitern_account_wallets(account: &AccountView) -> Vec<ArbiternAccountWallet> {
    if account.verification_status != AccountVerificationStatus::Verified {
        return Vec::new();
    }
    arbitern_account_wallets_for(
        account.venue,
        &account.available_markets,
        account.wallet_profile,
    )
}

#[allow(clippy::too_many_lines)] // Keep the fixed arbitern wallet topology visible in one table.
pub(super) fn arbitern_account_wallets_for(
    venue: Venue,
    available_markets: &[MarketType],
    wallet_profile: AccountWalletProfile,
) -> Vec<ArbiternAccountWallet> {
    let available = available_markets.iter().copied().collect::<HashSet<_>>();
    let group = |name: &str,
                 markets: &[MarketType],
                 keep_empty: bool,
                 equity_kind: AccountWalletEquityKind| {
        let markets = markets
            .iter()
            .filter(|market| available.contains(market))
            .filter_map(|market| arbitern_formula_market_id(venue, *market))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        (keep_empty || !markets.is_empty()).then(|| ArbiternAccountWallet {
            name: name.to_owned(),
            markets,
            equity_kind,
        })
    };
    match venue {
        Venue::Binance => match wallet_profile {
            AccountWalletProfile::BinancePortfolio => [
                group(
                    "统一账户",
                    &[MarketType::UsdmFutures],
                    true,
                    AccountWalletEquityKind::Futures,
                ),
                group(
                    "现货钱包",
                    &[MarketType::Spot, MarketType::Stock],
                    true,
                    AccountWalletEquityKind::Spot,
                ),
            ]
            .into_iter()
            .flatten()
            .collect(),
            _ => [
                group(
                    "合约钱包",
                    &[MarketType::UsdmFutures],
                    false,
                    AccountWalletEquityKind::Futures,
                ),
                // 保留钱包分组用于账户权益展示，但只投影权限发现实际启用的 Spot/Stock。
                group(
                    "现货钱包",
                    &[MarketType::Spot, MarketType::Stock],
                    true,
                    AccountWalletEquityKind::Spot,
                ),
            ]
            .into_iter()
            .flatten()
            .collect(),
        },
        Venue::Bybit => group(
            "统一交易账户",
            &[MarketType::Futures, MarketType::Spot],
            true,
            AccountWalletEquityKind::Unified,
        )
        .into_iter()
        .collect(),
        Venue::Bitget => match wallet_profile {
            AccountWalletProfile::BitgetUnified => group(
                "统一账户",
                &[MarketType::Futures, MarketType::Spot],
                true,
                AccountWalletEquityKind::Unified,
            )
            .into_iter()
            .collect(),
            _ => [
                // arbitern classic create() 保留两个钱包对象，即便其中一个 markets 为空。
                group(
                    "合约钱包",
                    &[MarketType::Futures],
                    true,
                    AccountWalletEquityKind::Futures,
                ),
                group(
                    "现货钱包",
                    &[MarketType::Spot],
                    true,
                    AccountWalletEquityKind::Spot,
                ),
            ]
            .into_iter()
            .flatten()
            .collect(),
        },
        Venue::Gate | Venue::GateCrossEx => {
            let standard_wallets = match wallet_profile {
                AccountWalletProfile::GateUnified => vec![group(
                    "统一账户",
                    &[MarketType::Futures, MarketType::Spot],
                    true,
                    AccountWalletEquityKind::Unified,
                )],
                _ => vec![
                    group(
                        "合约钱包",
                        &[MarketType::Futures],
                        false,
                        AccountWalletEquityKind::Futures,
                    ),
                    group(
                        "现货钱包",
                        &[MarketType::Spot],
                        false,
                        AccountWalletEquityKind::Spot,
                    ),
                ],
            };
            standard_wallets
                .into_iter()
                .chain([
                    group(
                        "股票钱包",
                        &[MarketType::Stock],
                        false,
                        AccountWalletEquityKind::Stock,
                    ),
                    group(
                        "跨所账户",
                        &[MarketType::CrossExFutures, MarketType::CrossExSpot],
                        false,
                        AccountWalletEquityKind::CrossExchange,
                    ),
                ])
                .flatten()
                .collect()
        }
        Venue::Okx => group(
            "交易账户",
            &[MarketType::Swap, MarketType::Spot],
            true,
            AccountWalletEquityKind::Unified,
        )
        .into_iter()
        .collect(),
        Venue::Hyperliquid => group(
            "链上钱包",
            &[MarketType::Futures, MarketType::Spot],
            true,
            AccountWalletEquityKind::OnChain,
        )
        .into_iter()
        .collect(),
        Venue::Aster => [
            group(
                "合约钱包",
                &[MarketType::Futures],
                true,
                AccountWalletEquityKind::Futures,
            ),
            group(
                "现货钱包",
                &[MarketType::Spot],
                true,
                AccountWalletEquityKind::Spot,
            ),
        ]
        .into_iter()
        .flatten()
        .collect(),
        Venue::Kraken => group(
            "共享资金池",
            &[MarketType::Futures, MarketType::Spot],
            true,
            AccountWalletEquityKind::Shared,
        )
        .into_iter()
        .collect(),
    }
}

#[derive(Serialize)]
/// 账户及其聚合运行态。`account` 是脱敏持久化视图，`runtime` 是当前进程连接事实。
pub(super) struct AccountControlView {
    #[serde(flatten)]
    pub(super) account: AccountView,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) runtime: Option<AccountRuntimeView>,
    /// 旧记录迁移或显式刷新失败的脱敏原因；稳定权限本身来自账户持久库。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) discovery_error: Option<String>,
}

#[derive(Serialize)]
/// 账户事实的同 revision 快照；revision 来自 AccountMirror，前端可据此判断响应是否过期。
pub(super) struct AccountStateView {
    pub(super) revision: u64,
    pub(super) positions: Vec<AccountPosition>,
    pub(super) balances: Vec<AccountBalance>,
    pub(super) orders: Vec<AccountOrderUpdate>,
}
pub(super) async fn list_accounts(
    State(state): State<ControlApiState>,
) -> Json<ResourceItems<ArbiternAccountView>> {
    let accounts = state.accounts.list().await;
    let mut items = Vec::with_capacity(accounts.len());
    for account in accounts {
        let account_ready =
            !account.disabled && state.account_runtimes.status(&account.id).await.is_some();
        let mut view = ArbiternAccountView::from(account);
        if !account_ready {
            // arbitern account.list 只从 Ready accountStates 投影 wallets；启动发现失败、
            // 正在迁移或已禁用的账户仍列出 DB 行，但钱包数组为空。
            view.wallets.clear();
        }
        items.push(view);
    }
    Json(ResourceItems { items })
}

pub(super) async fn account_state(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<Json<AccountStateView>, ApiError> {
    // Mirror 以 (Venue, account_id) 为账户事实范围；API 再按当前启用产品过滤，避免同一
    // 逻辑账户的其他产品或已停用产品泄露到页面。余额只展示非零项，减少 Spot 零资产噪声。
    let account = state
        .accounts
        .list()
        .await
        .into_iter()
        .find(|account| account.id == id)
        .ok_or_else(|| ApiError::not_found("account_not_found", "账户不存在。"))?;
    let scope = AccountScope {
        venue: account.venue,
        account_id: account.exchange_account_id,
    };
    let enabled_markets = account.enabled_markets.into_iter().collect::<HashSet<_>>();
    let revision = state.account_mirror.account_revision(&scope).await;
    let positions = state
        .account_mirror
        .positions(&scope)
        .await
        .into_iter()
        .filter(|position| enabled_markets.contains(&position.key.market_type))
        .collect();
    let balances = state
        .account_mirror
        .balances(&scope)
        .await
        .into_iter()
        .filter(|balance| {
            enabled_markets.contains(&balance.key.market_type)
                && (balance.total != Decimal::ZERO || balance.available != Decimal::ZERO)
        })
        .collect();
    let orders = state
        .account_mirror
        .orders(&scope)
        .await
        .into_iter()
        .filter(|order| enabled_markets.contains(&order.key.market_type))
        .collect();
    Ok(Json(AccountStateView {
        revision,
        positions,
        balances,
        orders,
    }))
}

pub(super) async fn list_account_routes() -> Json<Vec<AccountRouteView>> {
    Json(
        SUPPORTED_ACCOUNT_ROUTES
            .iter()
            .copied()
            .map(AccountRouteView::from)
            .collect(),
    )
}

/// 本进程访问交易所时使用的公网出口 IP，供用户填入交易所 API Key 的 IP 白名单。
#[derive(Debug, Clone, Serialize)]
pub(super) struct EgressIpView {
    ip: Option<String>,
}

static EGRESS_IP: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 通过公共回显服务探测出口地址；任一服务返回合法 IP 即成功。
async fn detect_egress_ip() -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .ok()?;
    for url in ["https://api.ipify.org", "https://ifconfig.me/ip"] {
        let Ok(response) = client.get(url).send().await else {
            continue;
        };
        let Ok(body) = response.text().await else {
            continue;
        };
        if let Ok(ip) = body.trim().parse::<std::net::IpAddr>() {
            return Some(ip.to_string());
        }
    }
    None
}

/// 部署启动时在后台探测出口 IP 并缓存，失败每 30 秒重试直到成功或停机。
/// 任务不持有其他状态、不参与交易链路，停机时由 `shutdown` 取消后自行退出，无需 join。
pub(crate) fn spawn_egress_ip_probe(shutdown: tokio_util::sync::CancellationToken) {
    tokio::spawn(async move {
        loop {
            if let Some(ip) = detect_egress_ip().await {
                tracing::info!(%ip, "detected control API egress IP");
                let _ = EGRESS_IP.set(ip);
                return;
            }
            tracing::warn!("egress IP detection failed; retrying in 30s");
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
            }
        }
    });
}

pub(super) async fn get_egress_ip() -> Json<EgressIpView> {
    Json(EgressIpView {
        ip: EGRESS_IP.get().cloned(),
    })
}
