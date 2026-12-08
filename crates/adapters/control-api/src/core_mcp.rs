//! Core v1 的 MCP（Model Context Protocol）入口：`/api/core/v1/mcp`。
//!
//! MCP 只是 Core v1 的另一种协议外形，不带来新权限。每个工具在进程内把请求转发给同一
//! Core v1 路由，沿用访问令牌的 scope、卡片授权、幂等键、If-Match 与错误语义；`tools/list`
//! 只列出调用令牌具备 scope 的工具。开关保存在控制目录的 `mcp-settings.json`，默认关闭；
//! 关闭时入口回 404。传输是 rmcp 的无状态 Streamable HTTP，只回 JSON，不保留会话。

use crate::{ApiError, map_access_token_service_error, unix_timestamp_ns};
use anyhow::Context;
use arb_domain::{AccessTokenScope, AccessTokenView};
use arb_engine_core::AccessTokenService;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use rmcp::{
    ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
        ToolAnnotations,
    },
    service::{RequestContext, RoleServer},
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::RwLock;
use tower::ServiceExt;

const FILE_NAME: &str = "mcp-settings.json";
/// MCP 入口在 Core v1 前缀下的路径。
pub(crate) const MCP_PATH: &str = "/mcp";
const MAX_REQUEST_BYTES: usize = 64 * 1_024;
const MAX_FORWARD_RESPONSE_BYTES: usize = 4 * 1_024 * 1_024;
const MAX_SYMBOLS: usize = 64;

/// 持久化的 MCP 开关；文件位于控制数据卷，镜像更新后沿用。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredMcpSettings {
    enabled: bool,
}

pub(crate) struct McpSettings {
    path: PathBuf,
    current: RwLock<StoredMcpSettings>,
}

impl McpSettings {
    pub(crate) fn load(directory: &Path) -> anyhow::Result<Self> {
        let path = directory.join(FILE_NAME);
        let current = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("failed to parse {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                StoredMcpSettings::default()
            }
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        Ok(Self {
            path,
            current: RwLock::new(current),
        })
    }

    async fn enabled(&self) -> bool {
        self.current.read().await.enabled
    }

    async fn set_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        let mut current = self.current.write().await;
        let next = StoredMcpSettings { enabled };
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(&next)?)?;
        fs::rename(&temporary, &self.path)?;
        *current = next;
        Ok(())
    }
}

/* ---------- 控制台设置：GET/PUT /api/v1/mcp ---------- */

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpSettingsView {
    enabled: bool,
    /// 相对站点根的入口路径；前端用当前 origin 拼完整地址。
    path: String,
    tools: Vec<McpToolView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpToolView {
    name: &'static str,
    scope: AccessTokenScope,
    read_only: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpSettingsRequest {
    enabled: bool,
}

async fn settings_view(settings: &McpSettings) -> McpSettingsView {
    McpSettingsView {
        enabled: settings.enabled().await,
        path: format!("{}{MCP_PATH}", crate::CORE_API_PREFIX),
        tools: TOOLS
            .iter()
            .map(|tool| McpToolView {
                name: tool.name,
                scope: tool.scope,
                read_only: tool.read_only,
            })
            .collect(),
    }
}

pub(crate) async fn get_settings(
    State(settings): State<Arc<McpSettings>>,
) -> Json<McpSettingsView> {
    Json(settings_view(&settings).await)
}

pub(crate) async fn put_settings(
    State(settings): State<Arc<McpSettings>>,
    Json(request): Json<McpSettingsRequest>,
) -> Result<Json<McpSettingsView>, ApiError> {
    settings
        .set_enabled(request.enabled)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(settings_view(&settings).await))
}

/// 控制台设置路由；调用方负责挂在会话认证之下。
pub(crate) fn settings_router(settings: Arc<McpSettings>) -> Router {
    Router::new()
        .route("/api/v1/mcp", get(get_settings).put(put_settings))
        .with_state(settings)
}

/* ---------- MCP 入口 ---------- */

/// 已验证的原始 Bearer，供工具转发到 Core v1 路由时原样携带。
#[derive(Clone)]
struct ForwardBearer(HeaderValue);

#[derive(Clone)]
struct GateState {
    settings: Arc<McpSettings>,
    tokens: Arc<AccessTokenService>,
}

/// 关闭时 404；开启后要求任一有效令牌，具体 scope 由各工具转发的 Core v1 路由判定。
async fn gate(State(state): State<GateState>, mut request: Request, next: Next) -> Response {
    if !state.settings.enabled().await {
        return ApiError::not_found("mcp_disabled", "MCP 未开启，请在设置中开启。").into_response();
    }
    match authenticate(&state.tokens, request.headers()).await {
        Ok((identity, bearer)) => {
            request.extensions_mut().insert(identity);
            request.extensions_mut().insert(bearer);
            next.run(request).await
        }
        Err(error) => {
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("Bearer realm=\"arbitern\""),
                );
            }
            response
        }
    }
}

async fn authenticate(
    tokens: &AccessTokenService,
    headers: &HeaderMap,
) -> Result<(AccessTokenView, ForwardBearer), ApiError> {
    let unauthorized = || {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_bearer",
            "需要有效的访问令牌。",
        )
    };
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values
        .next()
        .filter(|_| values.next().is_none())
        .ok_or_else(unauthorized)?;
    let text = value.to_str().map_err(|_| unauthorized())?;
    let mut parts = text.split_ascii_whitespace();
    let token = parts
        .next()
        .filter(|scheme| scheme.eq_ignore_ascii_case("Bearer"))
        .and_then(|_| parts.next())
        .filter(|_| parts.next().is_none())
        .ok_or_else(unauthorized)?;
    let identity = tokens
        .verify(token, unix_timestamp_ns().map_err(ApiError::internal)?)
        .await
        .map_err(map_access_token_service_error)?
        .ok_or_else(unauthorized)?;
    Ok((identity, ForwardBearer(value.clone())))
}

/// 在 Core v1 路由内挂载 MCP；`core` 是不含 MCP 的同一组 Core v1 路由，供工具转发。
pub(crate) fn router(
    core: Router,
    settings: Arc<McpSettings>,
    tokens: Arc<AccessTokenService>,
) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        // 入口部署在用户自己的域名后，Host 无法预知；令牌已防止 DNS rebinding 借用身份。
        .disable_allowed_hosts()
        // MCP 客户端不是浏览器；带 Origin 的请求一律拒绝。
        .enforce_origin_validation()
        .with_max_request_body_bytes(MAX_REQUEST_BYTES);
    let service = StreamableHttpService::new(
        move || Ok(ArbiternMcp { core: core.clone() }),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    Router::new()
        .route_service(MCP_PATH, service)
        .layer(middleware::from_fn_with_state(
            GateState { settings, tokens },
            gate,
        ))
}

/* ---------- 工具 ---------- */

struct ToolDef {
    name: &'static str,
    scope: AccessTokenScope,
    read_only: bool,
    description: &'static str,
    schema: fn() -> Value,
}

const TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "search_catalog",
        scope: AccessTokenScope::ReadCatalog,
        read_only: true,
        description: "Search the public instrument catalog. Returns {version,total,items,cursor}; pass the returned cursor with the same filters for the next page. Each item's `symbol` (venue:market_type:instrument) is the key the other tools take.",
        schema: || {
            json!({"type":"object","additionalProperties":false,"properties":{
                "q":{"type":"string","description":"Free-text filter, e.g. BTC"},
                "venue":{"type":"string","description":"Venue filter, e.g. Binance"},
                "market_type":{"type":"string","description":"Market type filter, e.g. Futures or Spot"},
                "cursor":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":200}}})
        },
    },
    ToolDef {
        name: "list_catalog_groups",
        scope: AccessTokenScope::ReadCatalog,
        read_only: true,
        description: "List catalog members grouped by (underlying, name), i.e. the same asset across venues and products. A group may span pages; merge members by (underlying, name).",
        schema: || {
            json!({"type":"object","additionalProperties":false,"properties":{
                "q":{"type":"string"},
                "cursor":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":200}}})
        },
    },
    ToolDef {
        name: "get_market_specs",
        scope: AccessTokenScope::ReadCatalog,
        read_only: true,
        description: "Trading rules for 1-64 symbols: price tick, quantity step, minimum quantity and notional, contract multiplier, maintenance margin tiers. Decimals are strings.",
        schema: symbols_schema,
    },
    ToolDef {
        name: "get_market_snapshot",
        scope: AccessTokenScope::ReadMarkets,
        read_only: true,
        description: "Latest best bid/ask for 1-64 symbols with source time and freshness (fresh, stale or unavailable). Times are nanoseconds.",
        schema: symbols_schema,
    },
    ToolDef {
        name: "get_funding",
        scope: AccessTokenScope::ReadMarkets,
        read_only: true,
        description: "Latest funding rate, interval and next settlement for 1-64 symbols. The rate is a ratio (\"0.0001\" = 0.01%). Spot returns not_applicable.",
        schema: symbols_schema,
    },
    ToolDef {
        name: "get_candles",
        scope: AccessTokenScope::ReadMarkets,
        read_only: true,
        description: "Closed 1m or UTC-aligned 5m candles for one market and pair in a millisecond window.",
        schema: || {
            json!({"type":"object","additionalProperties":false,"required":["market","pair","from","to"],"properties":{
                "market":{"type":"string","description":"Market key, e.g. Binance/Futures"},
                "pair":{"type":"string","description":"Native pair, e.g. BTCUSDT"},
                "from":{"type":"integer","description":"Window start, Unix milliseconds"},
                "to":{"type":"integer","description":"Window end, Unix milliseconds"},
                "interval":{"type":"string","enum":["1m","5m"]}}})
        },
    },
    ToolDef {
        name: "get_rate_history",
        scope: AccessTokenScope::ReadMarkets,
        read_only: true,
        description: "Native premium index or settled funding rate history for one market and pair in a millisecond window.",
        schema: || {
            json!({"type":"object","additionalProperties":false,"required":["market","pair","from","to","kind"],"properties":{
                "market":{"type":"string"},
                "pair":{"type":"string"},
                "from":{"type":"integer"},
                "to":{"type":"integer"},
                "kind":{"type":"string","enum":["premium","funding"]}}})
        },
    },
    ToolDef {
        name: "list_granted_cards",
        scope: AccessTokenScope::ReadCards,
        read_only: true,
        description: "List the strategy card IDs this token may read and the subset it may command.",
        schema: empty_schema,
    },
    ToolDef {
        name: "get_card",
        scope: AccessTokenScope::ReadCards,
        read_only: true,
        description: "Read one granted strategy card: status (running, disabled or reduce-only), quantity, closing and stopped, plus `etag`, the settings version card_command needs.",
        schema: || {
            json!({"type":"object","additionalProperties":false,"required":["card_id"],"properties":{
                "card_id":{"type":"string"}}})
        },
    },
    ToolDef {
        name: "card_command",
        scope: AccessTokenScope::CommandCards,
        read_only: false,
        description: "Send one command to a granted strategy card. enable resumes normal signals; disable pauses them (risk reduction still runs); close saves a zero target and reduces both legs; rebalance (mode fill or reduce) queues one rebalance. Read the card first and pass its etag; a stale etag fails with stale_card_settings and you must re-read. Reuse the same idempotency_key only to retry the identical command after a timeout.",
        schema: || {
            json!({"type":"object","additionalProperties":false,"required":["card_id","action","expected_etag","idempotency_key"],"properties":{
                "card_id":{"type":"string"},
                "action":{"type":"string","enum":["enable","disable","close","rebalance"]},
                "mode":{"type":"string","enum":["fill","reduce"],"description":"Required for rebalance only"},
                "expected_etag":{"type":"string","description":"etag returned by get_card"},
                "idempotency_key":{"type":"string","minLength":1,"maxLength":128,"description":"New unique key per command; same key only for retrying the same command"}}})
        },
    },
    ToolDef {
        name: "get_self_check",
        scope: AccessTokenScope::ReadSelfCheck,
        read_only: true,
        description: "Read the exchange self-check: schedule settings, latest report, up to 30 past runs and whether one is running.",
        schema: empty_schema,
    },
    ToolDef {
        name: "run_self_check",
        scope: AccessTokenScope::RunSelfCheck,
        read_only: false,
        description: "Start a public, read-only exchange self-check. Fails with self_check_busy if one is running; read the result later with get_self_check.",
        schema: empty_schema,
    },
];

fn empty_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{}})
}

fn symbols_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["symbols"],"properties":{
        "symbols":{"type":"array","minItems":1,"maxItems":MAX_SYMBOLS,"items":{"type":"string"},
            "description":"Full symbol keys venue:market_type:instrument from search_catalog"}}})
}

fn tool_spec(def: &ToolDef) -> Tool {
    let Value::Object(schema) = (def.schema)() else {
        unreachable!("tool schemas are JSON objects")
    };
    let annotations = ToolAnnotations::new()
        .read_only(def.read_only)
        .destructive(def.name == "card_command")
        .idempotent(def.read_only)
        .open_world(false);
    Tool::new(def.name, def.description, Arc::new(schema)).with_annotations(annotations)
}

#[derive(Clone)]
struct ArbiternMcp {
    core: Router,
}

/// 调用方身份由 `gate` 写入 HTTP 请求扩展，rmcp 把请求头部分放进上下文。
fn caller(context: &RequestContext<RoleServer>) -> Option<(AccessTokenView, ForwardBearer)> {
    let parts = context.extensions.get::<axum::http::request::Parts>()?;
    Some((
        parts.extensions.get::<AccessTokenView>()?.clone(),
        parts.extensions.get::<ForwardBearer>()?.clone(),
    ))
}

impl ServerHandler for ArbiternMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "arbitern",
                std::env::var("ARBITERN_VERSION").unwrap_or_else(|_| "dev".into()),
            ))
            .with_instructions(
                "Arbitern Core: read the instrument catalog, market data and funding, granted strategy cards and the exchange self-check. Symbols are venue:market_type:instrument keys from search_catalog. Decimals are strings. Only card-level commands exist; there is no raw order placement.",
            )
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "rmcp declares list_tools as an async trait method"
    )]
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        let scopes = caller(&context)
            .map(|(identity, _)| identity.scopes)
            .unwrap_or_default();
        Ok(ListToolsResult::with_all_items(
            TOOLS
                .iter()
                .filter(|def| scopes.contains(&def.scope))
                .map(tool_spec)
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::ErrorData> {
        let Some((identity, bearer)) = caller(&context) else {
            return Err(rmcp::ErrorData::internal_error(
                "missing caller identity",
                None,
            ));
        };
        let Some(def) = TOOLS.iter().find(|def| def.name == request.name) else {
            return Err(rmcp::ErrorData::invalid_params(
                format!("unknown tool {}", request.name),
                None,
            ));
        };
        let arguments = request.arguments.unwrap_or_default();
        if def.name == "list_granted_cards" {
            if !identity.scopes.contains(&def.scope) {
                return Ok(tool_error(&json!({"error":{"code":"insufficient_scope","message":"访问令牌缺少所需权限。"}})).into());
            }
            return Ok(tool_ok(json!({
                "readable": identity.grants.card_ids,
                "commandable": identity.grants.command_card_ids,
            }))
            .into());
        }
        let forward = match build_forward(def.name, &arguments) {
            Ok(forward) => forward,
            Err(message) => {
                return Ok(tool_error(
                    &json!({"error":{"code":"invalid_arguments","message":message}}),
                )
                .into());
            }
        };
        Ok(self.forward(forward, bearer).await.into())
    }
}

/// 一次转发到 Core v1 的请求；路径相对 Core v1 前缀。
struct Forward {
    method: Method,
    path_and_query: String,
    headers: Vec<(&'static str, String)>,
    body: Option<Value>,
}

impl Forward {
    fn get(path_and_query: String) -> Self {
        Self {
            method: Method::GET,
            path_and_query,
            headers: Vec::new(),
            body: None,
        }
    }
}

fn string_arg(arguments: &Map<String, Value>, name: &str) -> Result<Option<String>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("{name} must be a string")),
    }
}

fn required_string(arguments: &Map<String, Value>, name: &str) -> Result<String, String> {
    string_arg(arguments, name)?
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{name} is required"))
}

fn integer_arg(arguments: &Map<String, Value>, name: &str) -> Result<Option<i64>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("{name} must be an integer")),
    }
}

fn query(pairs: &[(&str, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

fn with_query(path: &str, pairs: &[(&str, String)]) -> String {
    if pairs.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", query(pairs))
    }
}

fn optional_pairs(
    arguments: &Map<String, Value>,
    names: &[&'static str],
) -> Result<Vec<(&'static str, String)>, String> {
    let mut pairs = Vec::new();
    for name in names {
        if *name == "limit" {
            if let Some(limit) = integer_arg(arguments, name)? {
                pairs.push((*name, limit.to_string()));
            }
        } else if let Some(value) = string_arg(arguments, name)? {
            pairs.push((*name, value));
        }
    }
    Ok(pairs)
}

fn symbol_pairs(arguments: &Map<String, Value>) -> Result<Vec<(&'static str, String)>, String> {
    let Some(Value::Array(items)) = arguments.get("symbols") else {
        return Err("symbols must be an array of symbol keys".into());
    };
    if items.is_empty() || items.len() > MAX_SYMBOLS {
        return Err(format!("symbols must hold 1-{MAX_SYMBOLS} keys"));
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(|symbol| ("symbol", symbol.to_owned()))
                .ok_or_else(|| "symbols must be strings".to_owned())
        })
        .collect()
}

fn history_pairs(
    arguments: &Map<String, Value>,
    last: &'static str,
    last_required: bool,
) -> Result<Vec<(&'static str, String)>, String> {
    let mut pairs = vec![
        ("market", required_string(arguments, "market")?),
        ("pair", required_string(arguments, "pair")?),
    ];
    for name in ["from", "to"] {
        let value = integer_arg(arguments, name)?.ok_or_else(|| format!("{name} is required"))?;
        pairs.push((name, value.to_string()));
    }
    match string_arg(arguments, last)? {
        Some(value) => pairs.push((last, value)),
        None if last_required => return Err(format!("{last} is required")),
        None => {}
    }
    Ok(pairs)
}

fn card_path(card_id: &str) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(card_id.as_bytes()).collect();
    format!("/cards/{encoded}")
}

fn build_forward(name: &str, arguments: &Map<String, Value>) -> Result<Forward, String> {
    Ok(match name {
        "search_catalog" => Forward::get(with_query(
            "/catalog",
            &optional_pairs(arguments, &["venue", "market_type", "q", "cursor", "limit"])?,
        )),
        "list_catalog_groups" => Forward::get(with_query(
            "/catalog/groups",
            &optional_pairs(arguments, &["q", "cursor", "limit"])?,
        )),
        "get_market_specs" => Forward::get(with_query("/markets/specs", &symbol_pairs(arguments)?)),
        "get_market_snapshot" => {
            Forward::get(with_query("/markets/snapshot", &symbol_pairs(arguments)?))
        }
        "get_funding" => Forward::get(with_query("/markets/funding", &symbol_pairs(arguments)?)),
        "get_candles" => Forward::get(with_query(
            "/markets/candles",
            &history_pairs(arguments, "interval", false)?,
        )),
        "get_rate_history" => Forward::get(with_query(
            "/markets/rates",
            &history_pairs(arguments, "kind", true)?,
        )),
        "get_card" => Forward::get(card_path(&required_string(arguments, "card_id")?)),
        "card_command" => {
            let card_id = required_string(arguments, "card_id")?;
            let action = required_string(arguments, "action")?;
            let etag = required_string(arguments, "expected_etag")?;
            if etag.trim() == "*" {
                return Err("expected_etag must be the etag from get_card, not *".into());
            }
            let key = required_string(arguments, "idempotency_key")?;
            let mut body = json!({ "action": action });
            if let Some(mode) = string_arg(arguments, "mode")? {
                body["mode"] = Value::String(mode);
            }
            Forward {
                method: Method::POST,
                path_and_query: format!("{}/commands", card_path(&card_id)),
                headers: vec![("if-match", etag), ("idempotency-key", key)],
                body: Some(body),
            }
        }
        "get_self_check" => Forward::get("/self-check".into()),
        "run_self_check" => Forward {
            method: Method::POST,
            path_and_query: "/self-check/run".into(),
            headers: Vec::new(),
            body: Some(json!({})),
        },
        _ => return Err(format!("unknown tool {name}")),
    })
}

impl ArbiternMcp {
    async fn forward(&self, forward: Forward, bearer: ForwardBearer) -> CallToolResult {
        match self.send(forward, bearer).await {
            Ok((status, etag, body)) if status.is_success() => {
                let mut value = body;
                if let (Some(etag), Value::Object(object)) = (etag, &mut value) {
                    object.insert("etag".into(), Value::String(etag));
                }
                if value.is_null() {
                    value = json!({ "accepted": true });
                }
                tool_ok(value)
            }
            Ok((status, _, body)) => {
                tool_error(&json!({ "status": status.as_u16(), "body": body }))
            }
            Err(error) => {
                tracing::warn!(%error, "MCP forward to Core v1 failed");
                tool_error(&json!({"error":{"code":"internal_error","message":"服务处理失败。"}}))
            }
        }
    }

    async fn send(
        &self,
        forward: Forward,
        bearer: ForwardBearer,
    ) -> anyhow::Result<(StatusCode, Option<String>, Value)> {
        let mut builder = axum::http::Request::builder()
            .method(forward.method)
            .uri(forward.path_and_query)
            .header(header::AUTHORIZATION, bearer.0);
        for (name, value) in forward.headers {
            builder = builder.header(name, value);
        }
        let body = match forward.body {
            Some(body) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&body)?)
            }
            None => Body::empty(),
        };
        let response = self.core.clone().oneshot(builder.body(body)?).await?;
        let status = response.status();
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = to_bytes(response.into_body(), MAX_FORWARD_RESPONSE_BYTES).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        Ok((status, etag, body))
    }
}

fn tool_ok(value: Value) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
    if value.is_object() {
        result.structured_content = Some(value);
    }
    result
}

fn tool_error(value: &Value) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(value.to_string())])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        let Value::Object(map) = value else { panic!() };
        map
    }

    #[test]
    fn symbols_repeat_in_order() {
        let forward = build_forward(
            "get_market_snapshot",
            &args(json!({"symbols":["Binance:Futures:BTCUSDT","OKX:Spot:BTC-USDT"]})),
        )
        .unwrap();
        assert_eq!(
            forward.path_and_query,
            "/markets/snapshot?symbol=Binance%3AFutures%3ABTCUSDT&symbol=OKX%3ASpot%3ABTC-USDT"
        );
    }

    #[test]
    fn card_command_requires_real_etag_and_key() {
        assert!(
            build_forward(
                "card_command",
                &args(json!({"card_id":"c1","action":"close","expected_etag":"*","idempotency_key":"k"}))
            )
            .is_err()
        );
        assert!(
            build_forward(
                "card_command",
                &args(json!({"card_id":"c1","action":"close","expected_etag":"\"7\""}))
            )
            .is_err()
        );
        let forward = build_forward(
            "card_command",
            &args(json!({"card_id":"c1","action":"rebalance","mode":"fill","expected_etag":"\"7\"","idempotency_key":"k1"})),
        )
        .unwrap();
        assert_eq!(forward.method, Method::POST);
        assert_eq!(forward.path_and_query, "/cards/c1/commands");
        assert_eq!(
            forward.body,
            Some(json!({"action":"rebalance","mode":"fill"}))
        );
    }

    #[test]
    fn every_tool_has_an_object_schema_and_builds() {
        for def in TOOLS {
            assert!((def.schema)().is_object(), "{}", def.name);
            let _ = tool_spec(def);
        }
    }

    /// 用真实令牌服务和 Core Bearer 中间件搭一个只含自检读取的 Core v1 路由。
    async fn mcp_fixture() -> (Router, Arc<McpSettings>, String, String, PathBuf) {
        use crate::core_bearer::{CoreBearerAuth, require_core_bearer};
        let tokens = crate::test_support::access_token_service();
        let reader = tokens
            .issue("mcp".into(), [AccessTokenScope::ReadSelfCheck].into(), 1)
            .await
            .unwrap()
            .token;
        let catalog = tokens
            .issue("catalog".into(), [AccessTokenScope::ReadCatalog].into(), 1)
            .await
            .unwrap()
            .token;
        let core = Router::new()
            .route(
                "/self-check",
                get(|| async { Json(json!({"running": false})) }),
            )
            .route_layer(middleware::from_fn_with_state(
                CoreBearerAuth {
                    tokens: tokens.clone(),
                    required_scope: AccessTokenScope::ReadSelfCheck,
                },
                require_core_bearer,
            ));
        let directory = std::env::temp_dir().join(format!(
            "arbitern-mcp-router-{}-{}",
            std::process::id(),
            fastrand_suffix()
        ));
        fs::create_dir_all(&directory).unwrap();
        let settings = Arc::new(McpSettings::load(&directory).unwrap());
        let router = core.clone().merge(router(core, settings.clone(), tokens));
        (router, settings, reader, catalog, directory)
    }

    fn fastrand_suffix() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    async fn rpc(router: &Router, token: Option<&str>, body: Value) -> (StatusCode, Value) {
        let method = body["method"].as_str().unwrap().to_owned();
        let mut request = axum::http::Request::builder()
            .method(Method::POST)
            .uri(MCP_PATH)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::HOST, "arbitern.example")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", method);
        if let Some(name) = body["params"]["name"].as_str() {
            request = request.header("Mcp-Name", name);
        }
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned())),
        )
    }

    fn meta() -> Value {
        json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
               "io.modelcontextprotocol/clientCapabilities": {}})
    }

    #[tokio::test]
    async fn endpoint_is_off_by_default_then_lists_and_forwards_by_scope() {
        let (router, settings, reader, catalog, directory) = mcp_fixture().await;
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta": meta()}});

        let (status, _) = rpc(&router, Some(&reader), list.clone()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "disabled endpoint must 404");

        settings.set_enabled(true).await.unwrap();
        let (status, _) = rpc(&router, None, list.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, body) = rpc(&router, Some(&reader), list.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let names: Vec<_> = body["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{body}"))
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["get_self_check"]);

        let call = |name: &str| {
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                   "params":{"name":name,"arguments":{},"_meta": meta()}})
        };
        let (status, body) = rpc(&router, Some(&reader), call("get_self_check")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["result"]["isError"], json!(false), "{body}");
        assert_eq!(body["result"]["structuredContent"]["running"], json!(false));

        // 没有 read:selfcheck 的令牌即使知道工具名，也由 Core v1 路由按原语义拒绝。
        let (_, body) = rpc(&router, Some(&catalog), call("get_self_check")).await;
        assert_eq!(body["result"]["isError"], json!(true), "{body}");
        assert!(body.to_string().contains("insufficient_scope"), "{body}");
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn legacy_clients_initialize_then_list_without_session() {
        let (router, settings, reader, _, directory) = mcp_fixture().await;
        settings.set_enabled(true).await.unwrap();
        let post = |body: Value| {
            let request = axum::http::Request::builder()
                .method(Method::POST)
                .uri(MCP_PATH)
                .header(header::HOST, "arbitern.example")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream")
                .header(header::AUTHORIZATION, format!("Bearer {reader}"))
                .header("MCP-Protocol-Version", "2025-11-25")
                .body(Body::from(body.to_string()))
                .unwrap();
            router.clone().oneshot(request)
        };
        let response = post(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},
            "clientInfo":{"name":"legacy","version":"0"}}}),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("\"tools\""), "{text}");
        let response = post(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .await
            .unwrap();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("get_self_check"), "{text}");
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn settings_default_off_and_persist() {
        let directory = std::env::temp_dir().join(format!("arbitern-mcp-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let _ = fs::remove_file(directory.join(FILE_NAME));
        let settings = McpSettings::load(&directory).unwrap();
        assert!(!settings.enabled().await);
        settings.set_enabled(true).await.unwrap();
        assert!(McpSettings::load(&directory).unwrap().enabled().await);
        fs::remove_dir_all(directory).unwrap();
    }
}
