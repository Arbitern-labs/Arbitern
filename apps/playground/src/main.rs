//! 交易所账户与权限的隔离网络实验入口。
//! 输入是 `.env` 注入的八个账户 Venue 凭据，输出账户快照、脱敏的产品发现或杠杆查询报告；
//! 本模块不保存凭据、不下单、不撤单、不划转，也不接入生产运行时。

mod leverage_smoke;

use std::{env, io, time::Duration, time::SystemTime, time::UNIX_EPOCH};

use adapter_aster::{AsterConnectionDiagnosticsAdapter, AsterCredentials};
use adapter_binance::{BinanceConnectionDiagnosticsAdapter, BinanceCredentials};
use adapter_bitget::{
    BitgetAccountMode, BitgetApiPermissions, BitgetConnectionDiagnosticsAdapter, BitgetCredentials,
};
use adapter_bybit::{
    BybitConnectionDiagnostics, BybitConnectionDiagnosticsAdapter, BybitCredentials,
};
use adapter_gate::{GateConnectionDiagnosticsAdapter, GateCredentials};
use adapter_hyperliquid::{HyperliquidConnectionDiagnosticsAdapter, HyperliquidCredentials};
use adapter_kraken::{KrakenConnectionDiagnosticsAdapter, KrakenCredentials};
use adapter_okx::{OkxConnectionDiagnosticsAdapter, OkxCredentials};
use dotenvy::dotenv;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

const API_BASE_URL: &str = "https://api.binance.com";
const BYBIT_API_BASE_URL: &str = "https://api.bybit.com";
const RECV_WINDOW_MS: u64 = 5_000;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = dotenv();
    let _ = rustls::crypto::ring::default_provider().install_default();

    // 阶段 1：加载本地忽略的 `.env`，再按显式子命令选择一次性网络实验。
    match env::args().nth(1).as_deref() {
        None | Some("binance-account") => run_binance_account().await,
        Some("bybit-permissions") => run_bybit_permissions().await,
        Some("account-permissions") => run_account_permissions().await,
        Some("leverage-limits") => Box::pin(leverage_smoke::run()).await,
        Some(command) => Err(io::Error::other(format!(
            "未知 playground 子命令 {command}；可用值：binance-account、bybit-permissions、account-permissions、leverage-limits"
        ))
        .into()),
    }
}

async fn run_binance_account() -> Result<(), Box<dyn std::error::Error>> {
    // 阶段 2：只从环境变量读取凭据，不把秘密写入源码或日志。
    let api_key = required_env("BINANCE_API_KEY")?;
    let api_secret = required_env_any(&["BINANCE_API_SECRET", "BINANCE_KEY"])?;

    // 阶段 3：按 Binance SIGNED 请求规则签名当前毫秒时间戳和完整查询串。
    let timestamp = unix_timestamp_millis()?;
    let query = format!("omitZeroBalances=true&recvWindow={RECV_WINDOW_MS}&timestamp={timestamp}");
    let signature = sign(&api_secret, &query)?;

    // 阶段 4：请求一次账户快照；本实验没有后台任务，响应完成后立即退出。
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?
        .get(format!(
            "{API_BASE_URL}/api/v3/account?{query}&signature={signature}"
        ))
        .header("X-MBX-APIKEY", api_key)
        .send()
        .await?;

    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        return Err(io::Error::other(format!("Binance 返回 HTTP {status}: {body}")).into());
    }

    let account: Value = serde_json::from_str(&body)?;

    println!("{}", serde_json::to_string_pretty(&account)?);

    Ok(())
}

async fn run_account_permissions() -> Result<(), Box<dyn std::error::Error>> {
    // 八组只读诊断彼此独立并发；单个交易所失败只进入该项报告，不遮蔽其他账户结果。
    let (binance, okx, bybit, bitget, gate, hyperliquid, aster, kraken) = tokio::join!(
        inspect_binance_permissions(),
        inspect_okx_permissions(),
        inspect_bybit_permissions(),
        inspect_bitget_permissions(),
        inspect_gate_permissions(),
        inspect_hyperliquid_permissions(),
        inspect_aster_permissions(),
        inspect_kraken_permissions(),
    );
    let accounts = [
        binance,
        okx,
        bybit,
        bitget,
        gate,
        hyperliquid,
        aster,
        kraken,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if accounts.is_empty() {
        return Err(io::Error::other(".env 中没有完整填写受支持的八个账户 Venue 凭据组").into());
    }
    let output = serde_json::json!({
        "check": "production_adapter_permission_diagnostics",
        "read_only_operation": true,
        "funds_permission_policy": "warning_only; does not change can_trade",
        "accounts": accounts,
    });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

async fn inspect_binance_permissions() -> Option<Value> {
    let mut values = match credential_group(&["BINANCE_API_KEY", "BINANCE_API_SECRET"]) {
        Ok(Some(values)) => values,
        Ok(None) => return None,
        Err(error) => return Some(permission_error("binance", error)),
    };
    let api_secret = values.pop().expect("credential group length checked");
    let api_key = values.pop().expect("credential group length checked");
    let adapter = match BinanceConnectionDiagnosticsAdapter::new(BinanceCredentials::new(
        api_key, api_secret,
    )) {
        Ok(adapter) => adapter,
        Err(error) => return Some(permission_error("binance", error)),
    };
    let diagnostics = match adapter.diagnose().await {
        Ok(diagnostics) => diagnostics,
        Err(error) => return Some(permission_error("binance", error)),
    };
    let portfolio_margin = diagnostics.portfolio_margin_retail_enabled;
    let portfolio_futures_account_access = if portfolio_margin {
        Some(adapter.futures_wallet_equity(true).await.is_ok())
    } else {
        None
    };
    // arbitern 对统一账户不读 apiRestrictions，固定发现三个产品；经典账户才使用产品开关，
    // 并且 Stock 始终存在。
    let mut markets = if portfolio_margin {
        vec!["usdm_futures", "spot", "stock"]
    } else {
        Vec::new()
    };
    if let Some(permissions) = diagnostics.api_permissions {
        if permissions.enable_futures {
            markets.push("usdm_futures");
        }
        if permissions.enable_spot_and_margin_trading {
            markets.push("spot");
        }
        markets.push("stock");
    }
    Some(serde_json::json!({
        "venue": "binance",
        "status": "ok",
        "can_trade": !markets.is_empty(),
        "tradable_markets": markets,
        "funds_permission_enabled": diagnostics.enable_withdrawals,
        "funds_permission_effect": "warning_only",
        "details": {
            "classic_enable_margin_flag": diagnostics.api_permissions.map(|value| value.enable_margin),
            "classic_enable_spot_and_margin_trading_flag": diagnostics.api_permissions.map(|value| value.enable_spot_and_margin_trading),
            "classic_enable_futures_flag": diagnostics.api_permissions.map(|value| value.enable_futures),
            "portfolio_futures_account_read": portfolio_futures_account_access,
            "account_mode": if portfolio_margin {
                "portfolio_margin"
            } else {
                "classic"
            },
        },
    }))
}

async fn inspect_okx_permissions() -> Option<Value> {
    let mut values = match credential_group(&["OKX_API_KEY", "OKX_API_SECRET", "OKX_PASSPHRASE"]) {
        Ok(Some(values)) => values,
        Ok(None) => return None,
        Err(error) => return Some(permission_error("okx", error)),
    };
    let passphrase = values.pop().expect("credential group length checked");
    let api_secret = values.pop().expect("credential group length checked");
    let api_key = values.pop().expect("credential group length checked");
    let adapter = match OkxConnectionDiagnosticsAdapter::new(OkxCredentials::new(
        api_key, api_secret, passphrase,
    )) {
        Ok(adapter) => adapter,
        Err(error) => return Some(permission_error("okx", error)),
    };
    let diagnostics = match adapter.diagnose().await {
        Ok(diagnostics) => diagnostics,
        Err(error) => return Some(permission_error("okx", error)),
    };
    let markets = if diagnostics.can_trade {
        match diagnostics.account_level.as_str() {
            "1" => vec!["spot"],
            "2" | "3" | "4" => vec!["swap", "spot"],
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    Some(serde_json::json!({
        "venue": "okx",
        "status": "ok",
        "can_trade": !markets.is_empty(),
        "tradable_markets": markets,
        "funds_permission_enabled": diagnostics.can_withdraw,
        "funds_permission_effect": "warning_only",
        "details": {
            "trade_token": diagnostics.can_trade,
            "account_level": diagnostics.account_level,
        },
    }))
}

async fn inspect_bybit_permissions() -> Option<Value> {
    let mut values = match credential_group(&["BYBIT_API_KEY", "BYBIT_API_SECRET"]) {
        Ok(Some(values)) => values,
        Ok(None) => return None,
        Err(error) => return Some(permission_error("bybit", error)),
    };
    let api_secret = values.pop().expect("credential group length checked");
    let api_key = values.pop().expect("credential group length checked");
    let adapter =
        match BybitConnectionDiagnosticsAdapter::new(BybitCredentials::new(api_key, api_secret)) {
            Ok(adapter) => adapter,
            Err(error) => return Some(permission_error("bybit", error)),
        };
    let diagnostics = match adapter.diagnose().await {
        Ok(diagnostics) => diagnostics,
        Err(error) => return Some(permission_error("bybit", error)),
    };
    let mut markets = Vec::new();
    if !diagnostics.read_only && (diagnostics.contract_trade || diagnostics.derivatives_trade) {
        markets.push("futures");
    }
    if !diagnostics.read_only && diagnostics.spot_trade {
        markets.push("spot");
    }
    Some(serde_json::json!({
        "venue": "bybit",
        "status": "ok",
        "can_trade": !markets.is_empty(),
        "tradable_markets": markets,
        "funds_permission_enabled": diagnostics.withdraw_enabled,
        "funds_permission_effect": "warning_only",
        "details": {
            "read_only": diagnostics.read_only,
            "contract_trade": diagnostics.contract_trade,
            "derivatives_trade": diagnostics.derivatives_trade,
            "spot_trade": diagnostics.spot_trade,
        },
    }))
}

async fn inspect_bitget_permissions() -> Option<Value> {
    let mut values =
        match credential_group(&["BITGET_API_KEY", "BITGET_API_SECRET", "BITGET_PASSPHRASE"]) {
            Ok(Some(values)) => values,
            Ok(None) => return None,
            Err(error) => return Some(permission_error("bitget", error)),
        };
    let passphrase = values.pop().expect("credential group length checked");
    let api_secret = values.pop().expect("credential group length checked");
    let api_key = values.pop().expect("credential group length checked");
    let adapter = match BitgetConnectionDiagnosticsAdapter::new(BitgetCredentials::new(
        api_key, api_secret, passphrase,
    )) {
        Ok(adapter) => adapter,
        Err(error) => return Some(permission_error("bitget", error)),
    };
    let diagnostics = match adapter.diagnose().await {
        Ok(diagnostics) => diagnostics,
        Err(error) => return Some(permission_error("bitget", error)),
    };
    let mut markets = Vec::new();
    if diagnostics.futures_trade {
        markets.push("futures");
    }
    if diagnostics.spot_trade {
        markets.push("spot");
    }
    let permission_checks = match diagnostics.api_permissions {
        BitgetApiPermissions::Classic {
            order_write,
            position_write,
            spot_write,
        } => serde_json::json!({
            "coow_order_write": order_write,
            "cpow_position_write": position_write,
            "stow_spot_write": spot_write,
        }),
        BitgetApiPermissions::Unified {
            read_and_write,
            uta_trade,
            uta_management,
        } => serde_json::json!({
            "read_and_write": read_and_write,
            "uta_trade": uta_trade,
            "uta_mgt": uta_management,
        }),
    };
    Some(serde_json::json!({
        "venue": "bitget",
        "status": "ok",
        "can_trade": !markets.is_empty(),
        "tradable_markets": markets,
        "funds_permission_enabled": diagnostics.withdraw_enabled,
        "funds_permission_effect": "warning_only",
        "details": {
            "account_mode": match diagnostics.account_mode {
                BitgetAccountMode::Classic => "classic",
                BitgetAccountMode::Unified => "unified",
            },
            "permission_checks": permission_checks,
            "futures_trade": diagnostics.futures_trade,
            "spot_trade": diagnostics.spot_trade,
        },
    }))
}

async fn inspect_gate_permissions() -> Option<Value> {
    let mut values = match credential_group(&["GATE_API_KEY", "GATE_API_SECRET"]) {
        Ok(Some(values)) => values,
        Ok(None) => return None,
        Err(error) => return Some(permission_error("gate", error)),
    };
    let api_secret = values.pop().expect("credential group length checked");
    let api_key = values.pop().expect("credential group length checked");
    let adapter =
        match GateConnectionDiagnosticsAdapter::new(GateCredentials::new(api_key, api_secret)) {
            Ok(adapter) => adapter,
            Err(error) => return Some(permission_error("gate", error)),
        };
    let diagnostics = match adapter.diagnose().await {
        Ok(diagnostics) => diagnostics,
        Err(error) => return Some(permission_error("gate", error)),
    };
    let mut markets = Vec::new();
    if diagnostics.futures_trade {
        markets.push("futures");
    }
    if diagnostics.spot_trade {
        markets.push("spot");
    }
    if diagnostics.stock_trade {
        markets.push("stock");
    }
    if diagnostics.cross_exchange_enabled {
        markets.push("cross_ex_futures");
        markets.push("cross_ex_spot");
    }
    Some(serde_json::json!({
        "venue": "gate",
        "status": "ok",
        "can_trade": !markets.is_empty(),
        "tradable_markets": markets,
        "funds_permission_enabled": null,
        "funds_permission_effect": "not_checked_by_arbitern_create",
        "details": {
            "account_mode": if diagnostics.unified_account { "unified" } else { "classic" },
            "futures_account_access": diagnostics.futures_trade,
            "spot_account_access": diagnostics.spot_trade,
            "stock_account_exists": diagnostics.stock_trade,
            "cross_exchange_account_enabled": diagnostics.cross_exchange_enabled,
        },
    }))
}

async fn inspect_hyperliquid_permissions() -> Option<Value> {
    let mut values = match credential_group(&["HYPERLIQUID_API_WALLET_PRIVATE_KEY"]) {
        Ok(Some(values)) => values,
        Ok(None) => return None,
        Err(error) => return Some(permission_error("hyperliquid", error)),
    };
    let private_key = values.pop().expect("credential group length checked");
    let requested_account = optional_env("HYPERLIQUID_ACCOUNT_ADDRESS").unwrap_or_default();
    let adapter = match HyperliquidConnectionDiagnosticsAdapter::new(
        HyperliquidCredentials::new(private_key, true),
        requested_account,
    ) {
        Ok(adapter) => adapter,
        Err(error) => return Some(permission_error("hyperliquid", error)),
    };
    let diagnostics = match adapter.diagnose().await {
        Ok(diagnostics) => diagnostics,
        Err(error) => return Some(permission_error("hyperliquid", error)),
    };
    Some(serde_json::json!({
        "venue": "hyperliquid",
        "status": "ok",
        "can_trade": true,
        "tradable_markets": ["futures", "spot"],
        "funds_permission_enabled": false,
        "funds_permission_effect": "not_applicable",
        "details": {
            "signer_type": if diagnostics.signer_is_agent { "api_wallet" } else { "direct_wallet" },
            "sub_account": diagnostics.vault_address.is_some(),
        },
    }))
}

async fn inspect_aster_permissions() -> Option<Value> {
    let mut values = match credential_group(&["ASTER_PRIVATE_KEY"]) {
        Ok(Some(values)) => values,
        Ok(None) => return None,
        Err(error) => return Some(permission_error("aster", error)),
    };
    let private_key = values.pop().expect("credential group length checked");
    let credentials = match AsterCredentials::new(private_key) {
        Ok(credentials) => credentials,
        Err(error) => return Some(permission_error("aster", error)),
    };
    let adapter = match AsterConnectionDiagnosticsAdapter::new(credentials) {
        Ok(adapter) => adapter,
        Err(error) => return Some(permission_error("aster", error)),
    };
    if let Err(error) = adapter.diagnose().await {
        return Some(permission_error("aster", error));
    }
    Some(serde_json::json!({
        "venue": "aster",
        "status": "ok",
        "can_trade": true,
        "tradable_markets": ["futures", "spot"],
        "funds_permission_enabled": null,
        "funds_permission_effect": "not_checked_by_arbitern_create",
        "details": {"futures_balance_access": true},
    }))
}

async fn inspect_kraken_permissions() -> Option<Value> {
    let mut values = match credential_group(&[
        "KRAKEN_SPOT_API_KEY",
        "KRAKEN_SPOT_API_SECRET",
        "KRAKEN_FUTURES_API_KEY",
        "KRAKEN_FUTURES_API_SECRET",
    ]) {
        Ok(Some(values)) => values,
        Ok(None) => return None,
        Err(error) => return Some(permission_error("kraken", error)),
    };
    let futures_api_secret = values.pop().expect("credential group length checked");
    let futures_api_key = values.pop().expect("credential group length checked");
    let spot_api_secret = values.pop().expect("credential group length checked");
    let spot_api_key = values.pop().expect("credential group length checked");
    let adapter = match KrakenConnectionDiagnosticsAdapter::new(KrakenCredentials::new(
        spot_api_key,
        spot_api_secret,
        futures_api_key,
        futures_api_secret,
    )) {
        Ok(adapter) => adapter,
        Err(error) => return Some(permission_error("kraken", error)),
    };
    if let Err(error) = adapter.diagnose().await {
        return Some(permission_error("kraken", error));
    }
    Some(serde_json::json!({
        "venue": "kraken",
        "status": "ok",
        "can_trade": true,
        "tradable_markets": ["futures", "spot"],
        "funds_permission_enabled": null,
        "funds_permission_effect": "not_checked_by_arbitern_create",
        "details": {
            "spot_balance_access": true,
            "futures_accounts_access": true,
        },
    }))
}

fn credential_group(names: &[&str]) -> Result<Option<Vec<String>>, io::Error> {
    let values = names
        .iter()
        .map(|name| optional_env(name))
        .collect::<Vec<_>>();
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    let missing = names
        .iter()
        .zip(&values)
        .filter_map(|(name, value)| value.is_none().then_some(*name))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(io::Error::other(format!(
            "凭据组不完整，缺少环境变量 {}",
            missing.join("、")
        )));
    }
    Ok(Some(values.into_iter().flatten().collect()))
}

fn permission_error(venue: &str, error: impl std::fmt::Display) -> Value {
    serde_json::json!({
        "venue": venue,
        "status": "error",
        "error": error.to_string(),
    })
}

async fn run_bybit_permissions() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = required_env("BYBIT_API_KEY")?;
    let api_secret = required_env("BYBIT_API_SECRET")?;

    // arbitern 0.0.80 直接读取 query-api 的原始权限数组；这里保留同一判断，同时不输出 UID、
    // Key、签名、请求头或完整私有响应。
    let query_api = fetch_bybit_query_api(&api_key, &api_secret).await?;
    let arbitern = parse_bybit_permissions(&query_api)?;

    // 再调用生产 Adapter，确保 playground 与真正保存账户时采用同一套 arbitern 门禁。
    let production =
        BybitConnectionDiagnosticsAdapter::new(BybitCredentials::new(api_key, api_secret))?
            .diagnose()
            .await?;
    arbitern.verify_production_adapter(&production)?;

    let output = serde_json::json!({
        "arbitern_0_0_80_check": {
            "futures_trade": arbitern.arbitern_futures_trade(),
            "spot_trade": arbitern.arbitern_spot_trade(),
            "rule": "readOnly=0 且 Derivatives/ContractTrade 或 Spot 数组非空"
        },
        "production_adapter_check": {
            "read_only": production.read_only,
            "contract_trade": production.contract_trade,
            "derivatives_trade": production.derivatives_trade,
            "futures_trade": production.contract_trade || production.derivatives_trade,
            "spot_trade": production.spot_trade,
            "withdraw_enabled": production.withdraw_enabled,
            "can_trade": !production.read_only
                && (production.contract_trade || production.derivatives_trade || production.spot_trade),
            "funds_permission_effect": "warning_only",
            "rule": "readOnly=0 且 Derivatives/ContractTrade 或 Spot 数组非空；Withdraw 仅在存在时记录提示"
        },
        "permission_values": {
            "ContractTrade": arbitern.contract_trade,
            "Derivatives": arbitern.derivatives,
            "Spot": arbitern.spot,
            "Wallet": arbitern.wallet
        },
        "matches_production_adapter": true
    });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

async fn fetch_bybit_query_api(
    api_key: &str,
    api_secret: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let timestamp = unix_timestamp_millis()?;
    let prehash = format!("{timestamp}{api_key}{RECV_WINDOW_MS}");
    let signature = sign(api_secret, &prehash)?;
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?
        .get(format!("{BYBIT_API_BASE_URL}/v5/user/query-api"))
        .header("X-BAPI-API-KEY", api_key)
        .header("X-BAPI-SIGN", signature)
        .header("X-BAPI-SIGN-TYPE", "2")
        .header("X-BAPI-TIMESTAMP", timestamp.to_string())
        .header("X-BAPI-RECV-WINDOW", RECV_WINDOW_MS.to_string())
        .send()
        .await?;
    let status = response.status();
    let value: Value = response.json().await?;
    let code = value.get("retCode").and_then(Value::as_i64).unwrap_or(-1);
    if !status.is_success() || code != 0 {
        let message = value
            .get("retMsg")
            .and_then(Value::as_str)
            .unwrap_or("unknown Bybit rejection");
        return Err(io::Error::other(format!(
            "Bybit query-api 失败：HTTP {status}，retCode={code}，retMsg={message}"
        ))
        .into());
    }
    Ok(value)
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct BybitPermissionReport {
    read_only: bool,
    contract_trade: Vec<String>,
    derivatives: Vec<String>,
    spot: Vec<String>,
    wallet: Vec<String>,
}

impl BybitPermissionReport {
    fn arbitern_futures_trade(&self) -> bool {
        !self.read_only && (!self.derivatives.is_empty() || !self.contract_trade.is_empty())
    }

    fn arbitern_spot_trade(&self) -> bool {
        !self.read_only && !self.spot.is_empty()
    }

    fn verify_production_adapter(
        &self,
        production: &BybitConnectionDiagnostics,
    ) -> Result<(), io::Error> {
        let contains =
            |values: &[String], required: &str| values.iter().any(|value| value == required);
        let contract_trade = !self.read_only && !self.contract_trade.is_empty();
        let derivatives_trade = !self.read_only && !self.derivatives.is_empty();
        let spot_trade = !self.read_only && !self.spot.is_empty();
        let withdraw_enabled = contains(&self.wallet, "Withdraw");
        if production.read_only == self.read_only
            && production.contract_trade == contract_trade
            && production.derivatives_trade == derivatives_trade
            && production.spot_trade == spot_trade
            && production.withdraw_enabled == withdraw_enabled
        {
            Ok(())
        } else {
            Err(io::Error::other(
                "playground 的 Bybit 权限解析与生产 Adapter 不一致",
            ))
        }
    }
}

fn parse_bybit_permissions(value: &Value) -> Result<BybitPermissionReport, io::Error> {
    let result = value
        .get("result")
        .ok_or_else(|| io::Error::other("Bybit query-api 缺少 result"))?;
    let permissions = result
        .get("permissions")
        .ok_or_else(|| io::Error::other("Bybit query-api 缺少 permissions"))?;
    Ok(BybitPermissionReport {
        read_only: required_integer(result, "readOnly")? != 0,
        contract_trade: required_string_array(permissions, "ContractTrade")?,
        derivatives: required_string_array(permissions, "Derivatives")?,
        spot: required_string_array(permissions, "Spot")?,
        wallet: optional_string_array(permissions, "Wallet"),
    })
}

fn required_integer(value: &Value, field: &'static str) -> Result<i64, io::Error> {
    value
        .get(field)
        .and_then(Value::as_i64)
        .ok_or_else(|| io::Error::other(format!("Bybit query-api 缺少 {field}")))
}

fn required_string_array(value: &Value, field: &'static str) -> Result<Vec<String>, io::Error> {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .ok_or_else(|| io::Error::other(format!("Bybit query-api 缺少 {field}")))
}

fn optional_string_array(value: &Value, field: &str) -> Vec<String> {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn required_env(name: &str) -> Result<String, io::Error> {
    optional_env(name).ok_or_else(|| io::Error::other(format!("请先设置环境变量 {name}")))
}

fn required_env_any(names: &[&str]) -> Result<String, io::Error> {
    names
        .iter()
        .find_map(|name| optional_env(name))
        .ok_or_else(|| io::Error::other(format!("请先设置环境变量 {}", names.join(" 或 "))))
}

fn optional_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

fn unix_timestamp_millis() -> Result<u64, io::Error> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| io::Error::other(format!("系统时间早于 Unix Epoch: {error}")))?
        .as_millis();

    u64::try_from(millis).map_err(|_| io::Error::other("当前时间戳超出 u64 范围"))
}

fn sign(secret: &str, payload: &str) -> Result<String, io::Error> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|error| io::Error::other(format!("无法初始化 HMAC: {error}")))?;
    mac.update(payload.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::{parse_bybit_permissions, sign};

    #[test]
    fn signs_the_exact_account_query() {
        let payload = "omitZeroBalances=true&recvWindow=5000&timestamp=1700000000000";

        assert_eq!(
            sign("test-secret", payload).unwrap(),
            "3e19910deb481b462de3ac9a5e9ee736f4138032ff4c44b1088b2cfd54be0d64"
        );
    }

    #[test]
    fn arbitern_and_production_accept_the_same_nonempty_groups() {
        let report = parse_bybit_permissions(&serde_json::json!({
            "result": {
                "readOnly": 0,
                "permissions": {
                    "ContractTrade": ["Order"],
                    "Derivatives": [],
                    "Spot": ["SpotTrade"],
                    "Wallet": ["AccountTransfer"]
                }
            }
        }))
        .unwrap();
        assert!(report.arbitern_futures_trade());
        assert!(report.arbitern_spot_trade());
        assert!(
            report
                .verify_production_adapter(&adapter_bybit::BybitConnectionDiagnostics {
                    exchange_account_id: "42".into(),
                    read_only: false,
                    contract_trade: true,
                    derivatives_trade: false,
                    spot_trade: true,
                    withdraw_enabled: false,
                })
                .is_ok()
        );
    }

    #[test]
    fn read_only_blocks_arbitern_products_but_withdraw_is_still_detected() {
        let report = parse_bybit_permissions(&serde_json::json!({
            "result": {
                "readOnly": 1,
                "permissions": {
                    "ContractTrade": ["Order", "Position"],
                    "Derivatives": ["DerivativesTrade"],
                    "Spot": ["SpotTrade"],
                    "Wallet": ["Withdraw"]
                }
            }
        }))
        .unwrap();
        assert!(!report.arbitern_futures_trade());
        assert!(!report.arbitern_spot_trade());
        assert!(
            report
                .verify_production_adapter(&adapter_bybit::BybitConnectionDiagnostics {
                    exchange_account_id: "42".into(),
                    read_only: true,
                    contract_trade: false,
                    derivatives_trade: false,
                    spot_trade: false,
                    withdraw_enabled: true,
                })
                .is_ok()
        );
    }
}
