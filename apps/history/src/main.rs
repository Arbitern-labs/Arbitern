//! 公開歷史插件入口。載入設定後提供面板和唯讀 HTTP 查詢，收到終止信號即停止接受請求。
//! 歷史快取由進程持有，目錄來自 Core，交易所客戶端只執行有時限的公開讀取。

mod catalog;
mod public_market;

use std::{env, fs, path::PathBuf, sync::Arc};

use adapter_polling::unix_timestamp_ns;
use anyhow::{Context, Result};
use arb_domain::{MarketChannel, Subscription};
use arb_history_service::{
    CandleInterval, HistoryError, HistoryService, HistoryWindow, MinuteCandlesView,
    RateHistoryKindView, RateHistoryView,
};
use arb_ports::ControlMarketQuery;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
};
use tower_http::{cors::CorsLayer, services::ServeFile};

use crate::{catalog::Catalog, public_market::PublicMarket};

struct App {
    catalog: Catalog,
    history: HistoryService,
    reads: tokio::sync::Semaphore,
    source: fn(Option<Subscription>) -> Box<dyn ControlMarketQuery>,
}

#[derive(Debug)]
struct ApiError(HistoryError);

impl ApiError {
    const fn new(status: u16, code: &'static str, message: &'static str) -> Self {
        Self(HistoryError {
            status,
            code,
            message,
        })
    }

    const fn busy() -> Self {
        Self::new(503, "history_busy", "公開歷史服務繁忙。")
    }

    const fn catalog_unavailable() -> Self {
        Self::new(503, "catalog_unavailable", "Core 品種目錄暫不可用。")
    }
}

impl From<HistoryError> for ApiError {
    fn from(error: HistoryError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let HistoryError {
            status,
            code,
            message,
        } = self.0;
        (
            StatusCode::from_u16(status).expect("valid history status"),
            Json(serde_json::json!({"error": {"code": code, "message": message, "details": {}}})),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CandleQuery {
    symbol: Option<String>,
    market: Option<String>,
    pair: Option<String>,
    from: i64,
    to: i64,
    interval: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RateQuery {
    symbol: Option<String>,
    market: Option<String>,
    pair: Option<String>,
    from: i64,
    to: i64,
    kind: RateHistoryKindView,
}

fn query_symbol(
    symbol: Option<String>,
    market: Option<String>,
    pair: Option<String>,
) -> Result<String, ApiError> {
    match (symbol, market, pair) {
        (Some(symbol), None, None) => Ok(symbol),
        (None, Some(market), Some(pair)) => {
            let (venue, product) = arb_history_service::legacy_market_route(&market)
                .ok_or(ApiError::new(400, "invalid_market", "市場代碼無效。"))?;
            Ok(format!("{}:{}:{pair}", venue.as_str(), product.as_str()))
        }
        _ => Err(ApiError::new(
            400,
            "invalid_symbol",
            "請指定完整品種鍵，或指定 market 與 pair。",
        )),
    }
}

fn market_id(request: &Subscription) -> String {
    arb_history_service::legacy_market_id(request.venue, request.market_type).map_or_else(
        || {
            format!(
                "{}:{}",
                request.venue.as_str(),
                request.market_type.as_str()
            )
        },
        str::to_owned,
    )
}

async fn candles(
    State(app): State<Arc<App>>,
    Query(query): Query<CandleQuery>,
) -> Result<Json<MinuteCandlesView>, ApiError> {
    let _permit = app.reads.try_acquire().map_err(|_| ApiError::busy())?;
    let interval = CandleInterval::parse(query.interval.as_deref())?;
    let window = interval.window(query.from, query.to)?;
    let symbol = query_symbol(query.symbol, query.market, query.pair)?;
    let request = app.catalog.resolve(&symbol).await?.into_subscription();
    let market = market_id(&request);
    let source = (app.source)(None);
    Ok(Json(
        app.history
            .candles(source.as_ref(), &request, market, interval, window, now()?)
            .await?,
    ))
}

async fn rates(
    State(app): State<Arc<App>>,
    Query(query): Query<RateQuery>,
) -> Result<Json<RateHistoryView>, ApiError> {
    let _permit = app.reads.try_acquire().map_err(|_| ApiError::busy())?;
    let window = HistoryWindow::daily(query.from, query.to)?;
    let symbol = query_symbol(query.symbol, query.market, query.pair)?;
    let item = app.catalog.resolve(&symbol).await?;
    let native_rate_market = item
        .native_history_symbol
        .as_deref()
        .and_then(catalog::parse_symbol)
        .map(|(venue, market_type, instrument)| Subscription {
            venue,
            market_type,
            instrument: instrument.to_owned(),
            channel: MarketChannel::BestBidAsk,
        });
    let request = item.into_subscription();
    let market = market_id(&request);
    let source = (app.source)(native_rate_market);
    Ok(Json(
        HistoryService::rates(
            source.as_ref(),
            &request,
            market,
            query.kind,
            window,
            now()?,
        )
        .await?,
    ))
}

fn now() -> Result<i64, ApiError> {
    unix_timestamp_ns().map_err(|_| ApiError::new(500, "internal_error", "服務時鐘不可用。"))
}

fn history_routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/v1/markets/minute-candles", get(candles))
        .route("/api/v1/markets/rate-history", get(rates))
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    max_concurrent_reads: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_concurrent_reads: 8,
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("TLS provider already installed"))?;
    // Read settings and credentials before opening the listener. The settings volume holds no cache.
    let settings_path = PathBuf::from(env::var("HISTORY_DATA_DIR")?).join("settings.json");
    let settings: Settings = match fs::read(settings_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("invalid history settings")?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        settings.max_concurrent_reads > 0,
        "max_concurrent_reads must be positive"
    );
    let app = Arc::new(App {
        catalog: Catalog::load(
            &env::var("ARBITERN_CORE_ORIGIN")?,
            &env::var("HISTORY_IDENTITIES_FILE")?,
        )?,
        history: HistoryService::default(),
        reads: tokio::sync::Semaphore::new(usize::from(settings.max_concurrent_reads)),
        source: |native_rate_market| Box::new(PublicMarket { native_rate_market }),
    });
    let panel = PathBuf::from(env::var("HISTORY_PANEL_DIR")?);
    let router = history_routes()
        .route("/healthz", get(|| async { "ok" }))
        .route_service("/", ServeFile::new(panel.join("index.html")))
        .route_service("/panel.js", ServeFile::new(panel.join("panel.js")))
        .layer(
            CorsLayer::new()
                .allow_origin(tower_http::cors::Any)
                .allow_methods([axum::http::Method::GET]),
        )
        .with_state(app);

    // Axum owns in-flight requests. The shutdown signal drains them before the child exits.
    let port = env::var("PORT")
        .unwrap_or_else(|_| "8790".into())
        .parse::<u16>()?;
    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = terminate.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
