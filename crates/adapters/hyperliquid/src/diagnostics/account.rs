//! 校验 Hyperliquid API Wallet 私钥与主账户/子账户关系，并发现可用于运行时装配的交易所账户身份。
//! 输入是凭据和可选账户地址，输出脱敏诊断结果；误填 signer 自身地址时按未填处理，本模块不保存凭据，
//! 也不启动行情、账户或订单会话。

use crate::shared::credentials::HyperliquidCredentials;
use arb_ports::AccountDataError;
use futures_util::future::try_join_all;
use k256::ecdsa::SigningKey;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha3::{Digest, Keccak256};
use std::time::Duration;

/// Hyperliquid API-wallet relationship resolved to the actual account queried by Info.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct HyperliquidConnectionDiagnostics {
    pub exchange_account_id: String,
    pub signer_address: String,
    pub signer_is_agent: bool,
    /// Hyperliquid action signing uses the requested sub-account as `vaultAddress`; master/direct
    /// accounts leave it absent.
    pub vault_address: Option<String>,
}

#[derive(Clone)]
pub struct HyperliquidConnectionDiagnosticsAdapter {
    client: reqwest::Client,
    base_url: &'static str,
    credentials: HyperliquidCredentials,
    requested_account: Option<String>,
}

impl HyperliquidConnectionDiagnosticsAdapter {
    /// Builds the Hyperliquid account-discovery Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication error for malformed account addresses, private keys, or HTTP
    /// client configuration.
    pub fn new(
        credentials: HyperliquidCredentials,
        requested_account: impl Into<String>,
    ) -> Result<Self, AccountDataError> {
        let requested_account = optional_address(&requested_account.into())?;
        derive_signer_address(credentials.private_key_hex())?;
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| AccountDataError::Authentication(error.to_string()))?,
            base_url: if credentials.is_mainnet() {
                "https://api.hyperliquid.xyz"
            } else {
                "https://api.hyperliquid-testnet.xyz"
            },
            credentials,
            requested_account,
        })
    }

    /// Verifies the signer role and its relationship to the requested master/sub-account.
    ///
    /// # Errors
    ///
    /// Rejects vault/sub-account signers, expired agents, unrelated accounts, and unfunded direct
    /// signers using stage-specific codes. A `missing` role continues as a possible direct signer.
    pub async fn diagnose(&self) -> Result<HyperliquidConnectionDiagnostics, AccountDataError> {
        let signer = derive_signer_address(self.credentials.private_key_hex())?;
        let signer_role = self.user_role(&signer).await?;
        let (signer_is_agent, master) = resolve_signer_identity(&signer_role, &signer)?;
        let requested_was_supplied = self.requested_account.is_some();
        let requested_account = select_requested_account(
            self.requested_account.as_deref(),
            &signer,
            &master,
            signer_is_agent,
        );
        if requested_account != master {
            let target_role = self.user_role(&requested_account).await?;
            let target_role_name = role_name(&target_role)?;
            // An absent or malformed master address fails the ownership comparison.
            let target_master = role_address(&target_role, "master")
                .and_then(normalize_address)
                .unwrap_or_default();
            if target_role_name != "subAccount" || target_master != master {
                return Err(rejected(
                    "hyperliquid_account_mismatch",
                    format!(
                        "requested address is role {target_role_name} and is not a sub-account of the API Wallet master"
                    ),
                ));
            }
        }

        if signer_is_agent {
            self.reject_expired_agent(&master, &signer).await?;
        } else if !requested_was_supplied && !self.has_supported_balance(&signer).await? {
            return Err(rejected(
                "hyperliquid_unapproved_key",
                "direct signer has no supported spot balance or perpetual account value".into(),
            ));
        }

        Ok(HyperliquidConnectionDiagnostics {
            exchange_account_id: requested_account.clone(),
            signer_address: signer,
            signer_is_agent,
            vault_address: (requested_account != master).then_some(requested_account),
        })
    }

    /// Computes `arbitern`'s on-chain wallet equity across supported stable Spot balances and every
    /// perpetual DEX cross-margin account.
    ///
    /// # Errors
    ///
    /// Returns a typed Info API error or rejects malformed balances/account-value fields.
    pub async fn onchain_wallet_equity(&self, account: &str) -> Result<Decimal, AccountDataError> {
        let account = normalize_address(account)?;
        let spot = self
            .info(json!({"type":"spotClearinghouseState","user":account}))
            .await?;
        let dexes = self.info(json!({"type":"perpDexs"})).await?;
        let dex_names = parse_perp_dex_names(&dexes)?;
        let perps = try_join_all(dex_names.into_iter().map(|dex| {
            let payload = dex.map_or_else(
                || json!({"type":"clearinghouseState","user":account}),
                |dex| json!({"type":"clearinghouseState","user":account,"dex":dex}),
            );
            self.info(payload)
        }))
        .await?;
        parse_onchain_wallet_equity(&spot, &perps)
    }

    async fn user_role(&self, user: &str) -> Result<Value, AccountDataError> {
        self.info(json!({"type":"userRole","user":user})).await
    }

    async fn reject_expired_agent(
        &self,
        master: &str,
        signer: &str,
    ) -> Result<(), AccountDataError> {
        let agents = self
            .info(json!({"type":"extraAgents","user":master}))
            .await?;
        let now = unix_millis()?;
        if let Some(agent) = agents.as_array().and_then(|agents| {
            agents.iter().find(|agent| {
                agent
                    .get("address")
                    .and_then(Value::as_str)
                    .is_some_and(|address| address.eq_ignore_ascii_case(signer))
            })
        }) && agent
            .get("validUntil")
            .and_then(Value::as_u64)
            .is_some_and(|until| until <= now)
        {
            return Err(rejected(
                "hyperliquid_agent_expired",
                "API Wallet authorization has expired".into(),
            ));
        }
        Ok(())
    }

    async fn has_supported_balance(&self, user: &str) -> Result<bool, AccountDataError> {
        let spot = self
            .info(json!({"type":"spotClearinghouseState","user":user}))
            .await?;
        if spot.get("tokenToAvailableAfterMaintenance").is_some() {
            return Ok(has_supported_balance_values(&spot, &[]));
        }
        let dexes = self.info(json!({"type":"perpDexs"})).await?;
        let dex_names = parse_perp_dex_names(&dexes)?;
        let perps = try_join_all(dex_names.into_iter().map(|dex| {
            let payload = dex.map_or_else(
                || json!({"type":"clearinghouseState","user":user}),
                |dex| json!({"type":"clearinghouseState","user":user,"dex":dex}),
            );
            self.info(payload)
        }))
        .await?;
        Ok(has_supported_balance_values(&spot, &perps))
    }

    async fn info(&self, payload: Value) -> Result<Value, AccountDataError> {
        let response = self
            .client
            .post(format!("{}/info", self.base_url))
            .json(&payload)
            .send()
            .await
            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
        if !(200..300).contains(&status) || value.is_string() {
            return Err(AccountDataError::Rejected {
                status,
                code: "hyperliquid_info_error".into(),
                message: value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned),
            });
        }
        Ok(value)
    }
}

fn derive_signer_address(private_key_hex: &str) -> Result<String, AccountDataError> {
    let value = private_key_hex
        .strip_prefix("0x")
        .unwrap_or(private_key_hex);
    let bytes = hex::decode(value)
        .map_err(|_| AccountDataError::Authentication("private key is not hex".into()))?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
        AccountDataError::Authentication("private key must contain 32 bytes".into())
    })?;
    let signing_key = SigningKey::from_bytes((&bytes).into())
        .map_err(|_| AccountDataError::Authentication("invalid secp256k1 key".into()))?;
    let point = signing_key.verifying_key().to_encoded_point(false);
    let digest = Keccak256::digest(&point.as_bytes()[1..]);
    Ok(format!("0x{}", hex::encode(&digest[12..])))
}

fn normalize_address(value: &str) -> Result<String, AccountDataError> {
    let raw = value.strip_prefix("0x").unwrap_or(value);
    let bytes = hex::decode(raw)
        .map_err(|_| AccountDataError::Authentication("account address is not hex".into()))?;
    if bytes.len() != 20 {
        return Err(AccountDataError::Authentication(
            "account address must contain 20 bytes".into(),
        ));
    }
    Ok(format!("0x{}", hex::encode(bytes)))
}

fn optional_address(value: &str) -> Result<Option<String>, AccountDataError> {
    if value.is_empty() {
        Ok(None)
    } else {
        normalize_address(value).map(Some)
    }
}

fn select_requested_account(
    requested_account: Option<&str>,
    signer: &str,
    master: &str,
    signer_is_agent: bool,
) -> String {
    // API Wallet 地址只能签名，不能作为 Info 查询账户。用户把 signer 复制进可选账户框时，
    // 与留空保持同义并解析 owner；其他地址仍必须经过后续 sub-account 归属校验。
    if signer_is_agent && requested_account == Some(signer) {
        master.to_owned()
    } else {
        requested_account.unwrap_or(master).to_owned()
    }
}

fn role_name(value: &Value) -> Result<&str, AccountDataError> {
    value
        .get("role")
        .and_then(Value::as_str)
        .ok_or_else(|| AccountDataError::Transport("Hyperliquid userRole omitted role".into()))
}

fn role_address<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, AccountDataError> {
    value
        .pointer(&format!("/data/{field}"))
        .and_then(Value::as_str)
        .ok_or_else(|| AccountDataError::Rejected {
            status: 200,
            code: "hyperliquid_role_data_missing".into(),
            message: format!("Hyperliquid userRole omitted data.{field}"),
        })
}

fn resolve_signer_identity(
    role_value: &Value,
    signer: &str,
) -> Result<(bool, String), AccountDataError> {
    let role = role_name(role_value)?;
    match role {
        "agent" => Ok((true, normalize_address(role_address(role_value, "user")?)?)),
        // Hyperliquid returns `missing` for an address without a registered special role. arbitern
        // treats that response as a possible direct signer and lets the subsequent account/balance
        // checks decide whether it is usable.
        "user" | "missing" => Ok((false, signer.to_owned())),
        "subAccount" | "vault" => Err(rejected(
            "hyperliquid_invalid_signer_role",
            format!("signer role {role} cannot sign directly for a trading account"),
        )),
        _ => Err(rejected(
            "hyperliquid_unknown_signer_role",
            format!("unsupported signer role {role}"),
        )),
    }
}

fn decimal_non_zero(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<rust_decimal::Decimal>().ok())
        .is_some_and(|value| !value.is_zero())
}

fn has_supported_balance_values(spot: &Value, perps: &[Value]) -> bool {
    let spot_non_zero = spot
        .get("balances")
        .and_then(Value::as_array)
        .is_some_and(|balances| {
            balances
                .iter()
                .any(|balance| decimal_non_zero(balance.get("total")))
        });
    spot_non_zero
        || perps
            .iter()
            .any(|perp| decimal_non_zero(perp.pointer("/crossMarginSummary/accountValue")))
}

fn parse_perp_dex_names(value: &Value) -> Result<Vec<Option<String>>, AccountDataError> {
    let rows = value.as_array().ok_or_else(|| {
        AccountDataError::Transport("Hyperliquid perpDexs response is not an array".into())
    })?;
    let mut names = Vec::with_capacity(rows.len().max(1));
    for row in rows {
        if row.is_null() {
            names.push(None);
        } else if let Some(name) = row
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| row.as_str())
        {
            names.push(Some(name.to_owned()));
        } else {
            return Err(AccountDataError::Transport(
                "Hyperliquid perpDexs row omitted name".into(),
            ));
        }
    }
    if names.is_empty() {
        names.push(None);
    }
    Ok(names)
}

fn parse_onchain_wallet_equity(spot: &Value, perps: &[Value]) -> Result<Decimal, AccountDataError> {
    const QUOTES: [&str; 7] = ["USDT", "USDC", "USD1", "FDUSD", "USDE", "USD", "U"];
    let balances = spot
        .get("balances")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AccountDataError::Transport(
                "Hyperliquid spotClearinghouseState omitted balances".into(),
            )
        })?;
    let mut equity = Decimal::ZERO;
    for balance in balances {
        let coin = balance.get("coin").and_then(Value::as_str).ok_or_else(|| {
            AccountDataError::Transport("Hyperliquid spot balance omitted coin".into())
        })?;
        if QUOTES.contains(&coin) {
            equity += decimal_value(balance.get("total"), "Hyperliquid spot total")?;
        }
    }
    // arbitern does not add perpetual account values when the Spot response carries this isolated
    // maintenance field; otherwise every default/named perp DEX contributes accountValue.
    if spot.get("tokenToAvailableAfterMaintenance").is_none() {
        for perp in perps {
            equity += decimal_value(
                perp.pointer("/crossMarginSummary/accountValue"),
                "Hyperliquid crossMarginSummary.accountValue",
            )?;
        }
    }
    Ok(equity)
}

fn decimal_value(value: Option<&Value>, field: &str) -> Result<Decimal, AccountDataError> {
    value
        .and_then(|value| match value {
            Value::String(value) => value.parse().ok(),
            Value::Number(value) => value.to_string().parse().ok(),
            _ => None,
        })
        .ok_or_else(|| AccountDataError::Transport(format!("{field} is missing or invalid")))
}

fn rejected(code: &str, message: String) -> AccountDataError {
    AccountDataError::Rejected {
        status: 200,
        code: code.into(),
        message,
    }
}

fn unix_millis() -> Result<u64, AccountDataError> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AccountDataError::Authentication("system clock before Unix epoch".into()))?
        .as_millis();
    u64::try_from(millis)
        .map_err(|_| AccountDataError::Authentication("system clock is out of range".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_the_known_ethereum_address_for_private_key_one() {
        assert_eq!(
            derive_signer_address(
                "0000000000000000000000000000000000000000000000000000000000000001"
            )
            .unwrap(),
            "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        );
    }

    #[test]
    fn normalizes_checksum_addresses_without_changing_identity() {
        assert_eq!(
            normalize_address("0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf").unwrap(),
            "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        );
    }

    #[test]
    fn an_empty_requested_address_lets_discovery_resolve_the_owner() {
        assert_eq!(optional_address("").unwrap(), None);
    }

    #[test]
    fn missing_role_continues_as_a_possible_direct_signer() {
        let signer = "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
        assert_eq!(
            resolve_signer_identity(&json!({"role":"missing"}), signer).unwrap(),
            (false, signer.to_owned())
        );
    }

    #[test]
    fn agent_role_resolves_the_master_account() {
        let signer = "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
        let master = "0x0000000000000000000000000000000000000001";
        assert_eq!(
            resolve_signer_identity(&json!({"role":"agent","data":{"user":master}}), signer,)
                .unwrap(),
            (true, master.to_owned())
        );
    }

    #[test]
    fn agent_address_in_the_optional_account_field_is_treated_as_empty() {
        let signer = "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
        let master = "0x0000000000000000000000000000000000000001";
        assert_eq!(
            select_requested_account(Some(signer), signer, master, true),
            master
        );
    }

    #[test]
    fn a_distinct_requested_account_still_requires_subaccount_validation() {
        let signer = "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
        let master = "0x0000000000000000000000000000000000000001";
        let requested = "0x0000000000000000000000000000000000000002";
        assert_eq!(
            select_requested_account(Some(requested), signer, master, true),
            requested
        );
    }

    #[test]
    fn subaccount_signing_key_is_rejected_before_account_queries() {
        let error = resolve_signer_identity(
            &json!({"role":"subAccount"}),
            "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf",
        )
        .unwrap_err();
        assert!(matches!(
            error,
            AccountDataError::Rejected { ref code, .. }
                if code == "hyperliquid_invalid_signer_role"
        ));
    }

    #[test]
    fn direct_signer_balance_checks_every_perp_dex() {
        assert!(has_supported_balance_values(
            &json!({"balances": []}),
            &[
                json!({"crossMarginSummary":{"accountValue":"0"}}),
                json!({"crossMarginSummary":{"accountValue":"2"}})
            ],
        ));
    }

    #[test]
    fn arbitern_equity_sums_supported_spot_quotes_and_every_perp_dex() {
        let equity = parse_onchain_wallet_equity(
            &json!({"balances":[
                {"coin":"USDC","total":"2"},
                {"coin":"USD1","total":"3"},
                {"coin":"BTC","total":"99"}
            ]}),
            &[
                json!({"crossMarginSummary":{"accountValue":"10"}}),
                json!({"crossMarginSummary":{"accountValue":"20"}}),
            ],
        )
        .unwrap();
        assert_eq!(equity, Decimal::from(35));
    }

    #[test]
    fn arbitern_equity_skips_perps_for_the_isolated_spot_shape() {
        let equity = parse_onchain_wallet_equity(
            &json!({
                "balances":[{"coin":"USDT","total":"7"}],
                "tokenToAvailableAfterMaintenance": []
            }),
            &[json!({"crossMarginSummary":{"accountValue":"20"}})],
        )
        .unwrap();
        assert_eq!(equity, Decimal::from(7));
    }
}
