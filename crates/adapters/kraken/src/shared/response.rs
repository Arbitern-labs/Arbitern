//! Kraken Spot 私有 REST 信封的共用错误分类。
//! 账户、执行与历史读取输入 HTTP 状态和已解析 JSON，获得确定拒绝或未分类错误。
//! 仅按官方已确认的参数/认证/资金错误分类；不重试、不推断旧订单终态，也不处理 Futures 协议。

use arb_ports::OrderExecutionError;
use serde_json::Value;

pub(crate) fn spot_response_error(status: u16, value: &Value) -> Option<OrderExecutionError> {
    let errors: Vec<_> = value
        .get("error")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if (200..300).contains(&status) && errors.is_empty() {
        return None;
    }
    let message = if errors.is_empty() {
        "unknown Kraken Spot rejection".into()
    } else {
        errors.join(", ")
    };
    // https://docs.kraken.com/exchange/guides/general/errors
    // Mixed/unclassified errors, nonces and service deadlines retain the original-order path.
    let authentication = |error: &&str| {
        matches!(
            *error,
            "EAPI:Invalid key"
                | "EAPI:Invalid signature"
                | "EGeneral:Permission denied"
                | "EAccount:Invalid permissions"
        )
    };
    if matches!(status, 200..=299 | 400 | 401 | 403)
        && errors.len() == 1
        && matches!(
            // https://docs-legacy.kraken.com/api/docs/guides/spot-errors/
            errors[0],
            "EOrder:Insufficient funds"
                | "EOrder:Insufficient margin"
                | "EOrder:Insufficient initial margin"
        )
    {
        return Some(OrderExecutionError::insufficient_funds(errors[0], message));
    }
    if matches!(status, 200..=299 | 400 | 401 | 403) && !errors.is_empty() {
        if errors.iter().all(authentication) {
            return Some(OrderExecutionError::Authentication(message));
        }
        if errors.iter().all(|error| {
            authentication(error)
                || *error == "EGeneral:Invalid arguments"
                || error.starts_with("EGeneral:Invalid arguments:")
                || *error == "ETrade:Invalid request"
        }) {
            return Some(OrderExecutionError::InvalidOrder(message));
        }
    }
    Some(OrderExecutionError::rejected(
        status,
        "kraken_spot",
        message,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_ports::AccountDataError;

    #[test]
    fn documented_parameter_and_authentication_errors_fail_fast_without_losing_unknown_outcomes() {
        for text in [
            "EGeneral:Invalid arguments",
            "EGeneral:Invalid arguments:cl_ord_id",
            "ETrade:Invalid request",
            "EAPI:Invalid key",
            "EAPI:Invalid signature",
            "EGeneral:Permission denied",
            "EAccount:Invalid permissions",
        ] {
            let error = spot_response_error(200, &serde_json::json!({"error":[text]})).unwrap();
            assert!(matches!(
                error,
                OrderExecutionError::InvalidOrder(_) | OrderExecutionError::Authentication(_)
            ));
            assert!(!AccountDataError::from(error).is_retryable_read());
        }
        for errors in [
            vec!["EService:Unavailable"],
            vec!["EService:Deadline elapsed"],
            vec!["EOrder:Rate limit exceeded"],
            vec!["EAPI:Invalid nonce"],
            vec!["EGeneral:Invalid arguments", "EService:Deadline elapsed"],
        ] {
            let error = spot_response_error(200, &serde_json::json!({"error":errors})).unwrap();
            assert!(matches!(error, OrderExecutionError::Rejected { .. }));
            assert!(AccountDataError::from(error).is_retryable_read());
        }
        for text in [
            "EOrder:Insufficient funds",
            "EOrder:Insufficient margin",
            "EOrder:Insufficient initial margin",
        ] {
            assert!(matches!(
                spot_response_error(200, &serde_json::json!({"error":[text]})),
                Some(OrderExecutionError::InsufficientFunds { code, .. }) if code == text
            ));
        }
        assert!(matches!(
            spot_response_error(
                503,
                &serde_json::json!({"error":["EGeneral:Invalid arguments"]})
            ),
            Some(OrderExecutionError::Rejected { status: 503, .. })
        ));
        assert!(spot_response_error(200, &serde_json::json!({"error":[],"result":{}})).is_none());
    }
}
