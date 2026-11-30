//! 覆盖生产 `PipelineSpec` 的只读公网 REST/WS 生命周期烟测。
//!
//! 输入是生产管线清单和少量由目录发现的样本 instrument，输出每路 REST 元数据/价格、首个
//! 原子 BBO、停止与 join 结果，并把脱敏摘要追加到 `/tmp/arbitern-public-all-routes.log`。
//! 本模块不启动 Application、账户、控制 API 或策略，也不复制 Adapter 工厂和协议解析。

use super::MarketPipelineManager;
use crate::{
    architecture_contract::{PIPELINES, PipelineSpec},
    subscription_registry::MarketPipelineControl,
};
use anyhow::{Context, Result, anyhow};
use arb_domain::{MarketChannel, MarketType, PairCatalogEntry, Subscription, TickType, Venue};
use arb_engine_core::{MarketChangeHub, MarketIngestor, MarketStore, TickStore};
use arb_ports::{PairCatalogError, PairCatalogPort};
use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    fs::File,
    io::{BufWriter, Write},
    sync::Arc,
    time::Duration,
};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const LOG_PATH: &str = "/tmp/arbitern-public-all-routes.log";
// Full catalogs include pagination and large responses; allow the existing slowest catalog budget.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(180);
const BBO_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct RouteCase {
    spec: PipelineSpec,
    instrument: Option<String>,
    selection_error: Option<String>,
}

#[derive(Debug)]
struct RouteReport {
    name: &'static str,
    instrument: String,
    rest: String,
    bbo: String,
    stop: String,
    failed: bool,
}

#[tokio::test]
#[ignore = "requires public REST/WebSocket access; no accounts, dotenv or orders"]
async fn public_all_routes_smoke() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut log = BufWriter::new(File::create(LOG_PATH).context("create public smoke log")?);
    writeln!(log, "public_all_routes_smoke start")?;

    let (cases, cross_ex_entries) = discover_cases().await;
    let routes = Arc::new(adapter_gate::CrossExRouteTable::new());
    if cross_ex_entries.is_empty() {
        writeln!(
            log,
            "cross_ex route scan blocked: catalog discovery unavailable"
        )?;
    } else {
        let _ = routes.reconcile(&cross_ex_entries);
        writeln!(
            log,
            "cross_ex route scan initialized entries={}",
            cross_ex_entries.len()
        )?;
    }

    let mut reports = Vec::with_capacity(cases.len());
    for case in cases {
        let report = run_case(&case, Arc::clone(&routes), &mut log).await;
        eprintln!(
            "{} {} rest={} bbo={} stop={}",
            report.name, report.instrument, report.rest, report.bbo, report.stop
        );
        reports.push(report);
    }

    let failed = reports.iter().filter(|report| report.failed).count();
    let blocked = reports
        .iter()
        .filter(|report| report.bbo.starts_with("blocked:"))
        .count();
    writeln!(
        log,
        "summary routes={} failed={} blocked={blocked}",
        reports.len(),
        failed
    )?;
    log.flush()?;
    if failed != 0 {
        let details = reports
            .iter()
            .filter(|report| report.failed)
            .map(|report| {
                format!(
                    "{}: rest={} bbo={} stop={}",
                    report.name, report.rest, report.bbo, report.stop
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(anyhow!(
            "public route smoke failed for {failed}/{} routes; see {LOG_PATH}: {details}",
            reports.len()
        ));
    }
    Ok(())
}

async fn discover_cases() -> (Vec<RouteCase>, Vec<PairCatalogEntry>) {
    let mut cases = PIPELINES
        .iter()
        .copied()
        .map(|spec| RouteCase {
            spec,
            instrument: static_instrument(spec).map(str::to_owned),
            selection_error: None,
        })
        .collect::<Vec<_>>();

    let mut cross_ex_entries = Vec::new();
    discover_for(
        &mut cases,
        (Venue::Binance, MarketType::Stock),
        discover_catalog_entry(
            adapter_binance::BinancePairCatalogAdapter::new(),
            MarketType::Stock,
            "AAPL",
        ),
    )
    .await;
    discover_for(
        &mut cases,
        (Venue::Gate, MarketType::Stock),
        discover_catalog_entry(
            adapter_gate::GatePairCatalogAdapter::new(),
            MarketType::Stock,
            "AAPL_USD",
        ),
    )
    .await;
    match discover_catalog_entries(
        adapter_gate::GateCrossExPairCatalogAdapter::new(),
        MarketType::Futures,
    )
    .await
    {
        Ok(entries) => {
            cross_ex_entries = entries;
            for market_type in [MarketType::Futures, MarketType::Spot] {
                let selected = select_btc_entry(&cross_ex_entries, market_type)
                    .map(|entry| entry.instrument.clone());
                set_discovered_case(
                    &mut cases,
                    (Venue::GateCrossEx, market_type),
                    selected,
                    "CrossEx catalog has no BTC sample",
                );
            }
        }
        Err(error) => {
            for market_type in [MarketType::Futures, MarketType::Spot] {
                set_case_error(
                    &mut cases,
                    (Venue::GateCrossEx, market_type),
                    format!("CrossEx catalog discovery {error}"),
                );
            }
        }
    }
    discover_for(
        &mut cases,
        (Venue::Hyperliquid, MarketType::Spot),
        discover_catalog_entry(
            adapter_hyperliquid::HyperliquidPairCatalogAdapter::new(),
            MarketType::Spot,
            "PURR/USDC",
        ),
    )
    .await;
    (cases, cross_ex_entries)
}

async fn discover_for(
    cases: &mut [RouteCase],
    route: (Venue, MarketType),
    result: impl std::future::Future<Output = Result<PairCatalogEntry, String>>,
) {
    match result.await {
        Ok(entry) => set_discovered_case(cases, route, Some(entry.instrument), "catalog empty"),
        Err(error) => set_case_error(cases, route, error),
    }
}

async fn discover_catalog_entry<A>(
    adapter: A,
    market_type: MarketType,
    preferred_instrument: &'static str,
) -> Result<PairCatalogEntry, String>
where
    A: PairCatalogPort,
{
    let entries = discover_catalog_entries(adapter, market_type).await?;
    entries
        .iter()
        .find(|entry| entry.instrument == preferred_instrument)
        .or_else(|| {
            entries
                .iter()
                .find(|entry| !entry.instrument.trim().is_empty())
        })
        .cloned()
        .ok_or_else(|| format!("catalog has no {market_type:?} instrument"))
}

async fn discover_catalog_entries<A>(
    adapter: A,
    market_type: MarketType,
) -> Result<Vec<PairCatalogEntry>, String>
where
    A: PairCatalogPort,
{
    let scope = adapter
        .scopes()
        .iter()
        .copied()
        .find(|scope| scope.market_types.contains(&market_type))
        .ok_or_else(|| format!("catalog has no {market_type:?} scope"))?;
    timeout(CATALOG_TIMEOUT, adapter.fetch_catalog(scope))
        .await
        .map_err(|_| "timeout".to_owned())?
        .map_err(|error| catalog_error(&error))
}

fn catalog_error(error: &PairCatalogError) -> String {
    match error {
        PairCatalogError::Transport(_) => "transport".to_owned(),
        PairCatalogError::Protocol(_) => "protocol".to_owned(),
    }
}

fn select_btc_entry(
    entries: &[PairCatalogEntry],
    market_type: MarketType,
) -> Option<&PairCatalogEntry> {
    let exact = match market_type {
        MarketType::Futures => "BINANCE_FUTURE_BTC_USDT",
        MarketType::Spot => "BINANCE_SPOT_BTC_USDT",
        _ => return None,
    };
    entries
        .iter()
        .find(|entry| entry.market_type == market_type && entry.instrument == exact)
        .or_else(|| {
            entries.iter().find(|entry| {
                entry.market_type == market_type
                    && entry.base_asset.eq_ignore_ascii_case("BTC")
                    && entry.quote_asset.eq_ignore_ascii_case("USDT")
            })
        })
}

fn set_discovered_case(
    cases: &mut [RouteCase],
    route: (Venue, MarketType),
    instrument: Option<String>,
    error: &'static str,
) {
    if let Some(case) = cases
        .iter_mut()
        .find(|case| (case.spec.venue, case.spec.market_type) == route)
    {
        case.instrument = instrument;
        case.selection_error = case.instrument.is_none().then(|| error.to_owned());
    }
}

fn set_case_error(cases: &mut [RouteCase], route: (Venue, MarketType), error: String) {
    if let Some(case) = cases
        .iter_mut()
        .find(|case| (case.spec.venue, case.spec.market_type) == route)
    {
        case.instrument = None;
        case.selection_error = Some(error);
    }
}

fn static_instrument(spec: PipelineSpec) -> Option<&'static str> {
    match (spec.venue, spec.market_type) {
        (Venue::Okx, MarketType::Swap) => Some("BTC-USDT-SWAP"),
        (Venue::Binance, MarketType::Spot | MarketType::CrossMargin | MarketType::UsdmFutures)
        | (Venue::Bybit | Venue::Bitget | Venue::Aster, MarketType::Futures | MarketType::Spot) => {
            Some("BTCUSDT")
        }
        (Venue::Okx, MarketType::Spot | MarketType::CrossMargin) => Some("BTC-USDT"),
        (Venue::Gate, MarketType::Futures | MarketType::Spot) => Some("BTC_USDT"),
        (Venue::Hyperliquid, MarketType::Futures) => Some("BTC"),
        (Venue::Kraken, MarketType::Futures) => Some("PF_XBTUSD"),
        (Venue::Kraken, MarketType::Spot) => Some("XBTUSD"),
        _ => None,
    }
}

async fn run_case(
    case: &RouteCase,
    routes: Arc<adapter_gate::CrossExRouteTable>,
    log: &mut BufWriter<File>,
) -> RouteReport {
    let instrument = case
        .instrument
        .clone()
        .unwrap_or_else(|| "<undiscovered>".into());
    let Some(instrument_value) = case.instrument.as_deref() else {
        let reason = format!(
            "blocked:{}",
            case.selection_error.as_deref().unwrap_or("sample")
        );
        let report = RouteReport {
            name: case.spec.runtime_name,
            instrument,
            rest: "blocked:sample".into(),
            bbo: reason,
            stop: "not_started".into(),
            failed: true,
        };
        write_report(log, &report);
        return report;
    };

    let (status_tx, _status_rx) = tokio::sync::mpsc::channel(256);
    let shutdown = CancellationToken::new();
    let ticks = Arc::new(TickStore::new());
    let changes = Arc::new(MarketChangeHub::new());
    let market_store = Arc::new(MarketStore::new());
    let ingestor = Arc::new(MarketIngestor::new(
        Arc::clone(&ticks),
        Arc::clone(&changes),
    ));
    let manager = MarketPipelineManager::new(
        status_tx,
        shutdown.clone(),
        ingestor,
        Arc::clone(&market_store),
        routes,
    );
    let subscription = Subscription {
        venue: case.spec.venue,
        market_type: case.spec.market_type,
        instrument: instrument_value.to_owned(),
        channel: MarketChannel::BestBidAsk,
    };
    let pair_id = arb_domain::market_pair_id(
        subscription.venue,
        subscription.market_type,
        &subscription.instrument,
    );
    ticks.reset(HashSet::from([pair_id])).await;
    changes.reset(HashSet::from([pair_id])).await;
    market_store
        .reset(HashSet::from([arb_domain::market_pair(
            subscription.venue,
            subscription.market_type,
            &subscription.instrument,
        )]))
        .await;
    let mut frames = changes.subscribe_frames(pair_id).await;

    let (rest, mut failed) = run_rest_snapshot(&manager, &case.spec, &subscription).await;
    let bbo = run_bbo(
        &manager,
        &case.spec,
        &subscription,
        &mut frames,
        pair_id,
        &mut failed,
    )
    .await;

    shutdown.cancel();
    let stop = match timeout(STOP_TIMEOUT, manager.shutdown_all()).await {
        Ok(Ok(())) => "ok:cancel+join".into(),
        Ok(Err(error)) => {
            failed = true;
            format!("failed:{}", compact(error))
        }
        Err(_) => {
            failed = true;
            "failed:timeout joining pipeline".into()
        }
    };
    let report = RouteReport {
        name: case.spec.runtime_name,
        instrument,
        rest,
        bbo,
        stop,
        failed,
    };
    write_report(log, &report);
    report
}

async fn run_rest_snapshot(
    manager: &MarketPipelineManager,
    spec: &PipelineSpec,
    subscription: &Subscription,
) -> (String, bool) {
    match manager.fetch_rest_snapshot(subscription).await {
        Ok((metadata, price)) => match validate_rest(spec, subscription, &metadata, price) {
            Ok(()) => (
                format!("ok price={price} qty_step={:?}", metadata.quantity_step),
                false,
            ),
            Err(error) => (format!("failed:{error}"), true),
        },
        Err(error) => (format!("failed:{}", compact(error)), true),
    }
}

async fn run_bbo(
    manager: &MarketPipelineManager,
    spec: &PipelineSpec,
    subscription: &Subscription,
    frames: &mut Option<tokio::sync::broadcast::Receiver<arb_engine_core::CommittedMarketFrame>>,
    pair_id: arb_domain::PairId,
    failed: &mut bool,
) -> String {
    let reconciled = manager
        .reconcile(
            (spec.venue, spec.market_type),
            HashSet::from([subscription.clone()]),
        )
        .await;
    match reconciled {
        Ok(()) => {
            if let Some(frames) = frames.as_mut() {
                match timeout(BBO_TIMEOUT, next_complete_bbo(frames, pair_id)).await {
                    Ok(Ok(committed)) => format!(
                        "ok fields=4 frame_version={} time_ns={}",
                        committed.update().frame_version(),
                        committed.frame().time_ns
                    ),
                    Ok(Err(error)) => {
                        *failed = true;
                        format!("failed:{error}")
                    }
                    Err(_) if is_known_price_only(*spec) => {
                        "blocked:public source exposes price-only frames".to_owned()
                    }
                    Err(_) => {
                        *failed = true;
                        "failed:timeout waiting for complete BBO".into()
                    }
                }
            } else {
                *failed = true;
                "failed:frame subscriber unavailable".into()
            }
        }
        Err(error) => {
            *failed = true;
            format!("failed:reconcile {}", compact(error))
        }
    }
}

fn validate_rest(
    spec: &PipelineSpec,
    subscription: &Subscription,
    metadata: &arb_domain::InstrumentMetadata,
    price: rust_decimal::Decimal,
) -> Result<(), String> {
    if metadata.venue != spec.venue
        || metadata.market_type != spec.market_type
        || metadata.instrument != subscription.instrument
        || metadata.pair
            != arb_domain::market_pair(spec.venue, spec.market_type, &subscription.instrument)
    {
        return Err("metadata identity mismatch".into());
    }
    if price <= rust_decimal::Decimal::ZERO {
        return Err("REST price is not positive".into());
    }
    if metadata
        .quantity_step
        .is_none_or(|step| step <= rust_decimal::Decimal::ZERO)
    {
        return Err("quantity step is not positive".into());
    }
    Ok(())
}

async fn next_complete_bbo(
    frames: &mut tokio::sync::broadcast::Receiver<arb_engine_core::CommittedMarketFrame>,
    pair_id: arb_domain::PairId,
) -> Result<arb_engine_core::CommittedMarketFrame, String> {
    loop {
        let committed = frames
            .recv()
            .await
            .map_err(|error| format!("frame stream {error}"))?;
        let frame = committed.frame();
        if frame.pair_id != pair_id {
            continue;
        }
        if is_complete_bbo(&frame) {
            return Ok(committed);
        }
    }
}

fn is_complete_bbo(frame: &arb_domain::MarketFrame) -> bool {
    const BBO: [TickType; 4] = [
        TickType::BidPrice,
        TickType::BidSize,
        TickType::AskPrice,
        TickType::AskSize,
    ];
    frame.values().len() == 4
        && BBO.iter().all(|kind| {
            frame
                .values()
                .iter()
                .any(|value| value.kind == *kind && value.value() > rust_decimal::Decimal::ZERO)
        })
}

fn is_known_price_only(spec: PipelineSpec) -> bool {
    (spec.venue, spec.market_type) == (Venue::Gate, MarketType::Stock)
}

fn write_report(log: &mut BufWriter<File>, report: &RouteReport) {
    let _ = writeln!(
        log,
        "{} instrument={} rest={} bbo={} stop={} outcome={}",
        report.name,
        report.instrument,
        report.rest,
        report.bbo,
        report.stop,
        if report.failed { "failed" } else { "ok" }
    );
    let _ = log.flush();
}

fn compact(error: impl Display) -> String {
    let text = error.to_string().replace(['\n', '\r'], " ");
    text.chars().take(240).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_samples_cover_only_known_native_mappings() {
        let mut routes = HashMap::new();
        for spec in PIPELINES {
            if let Some(instrument) = static_instrument(spec) {
                routes.insert((spec.venue, spec.market_type), instrument);
            }
        }
        assert_eq!(routes[&(Venue::Okx, MarketType::Swap)], "BTC-USDT-SWAP");
        assert_eq!(
            routes[&(Venue::Binance, MarketType::UsdmFutures)],
            "BTCUSDT"
        );
        assert_eq!(routes[&(Venue::Gate, MarketType::Futures)], "BTC_USDT");
        assert_eq!(routes[&(Venue::Kraken, MarketType::Spot)], "XBTUSD");
        assert_eq!(routes[&(Venue::Hyperliquid, MarketType::Futures)], "BTC");
        assert!(!routes.contains_key(&(Venue::Hyperliquid, MarketType::Spot)));
        assert!(!routes.contains_key(&(Venue::Binance, MarketType::Stock)));
        assert!(!routes.contains_key(&(Venue::Gate, MarketType::Stock)));
    }

    #[test]
    fn complete_bbo_requires_four_positive_values_in_one_frame() {
        let pair_id = arb_domain::market_pair_id(Venue::Bybit, MarketType::Spot, "BTCUSDT");
        let frame = arb_domain::MarketFrame::new(
            pair_id,
            None,
            1,
            0,
            [
                (TickType::BidPrice, rust_decimal::Decimal::ONE),
                (TickType::BidSize, rust_decimal::Decimal::ONE),
                (TickType::AskPrice, rust_decimal::Decimal::new(2, 0)),
                (TickType::AskSize, rust_decimal::Decimal::ONE),
            ],
        )
        .unwrap();
        assert!(is_complete_bbo(&frame));
        let incomplete = arb_domain::MarketFrame::new(
            pair_id,
            None,
            1,
            0,
            [
                (TickType::BidPrice, rust_decimal::Decimal::ONE),
                (TickType::AskPrice, rust_decimal::Decimal::new(2, 0)),
            ],
        )
        .unwrap();
        assert!(!is_complete_bbo(&incomplete));
    }
}
