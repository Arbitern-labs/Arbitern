//! Shared, dependency-light fixtures and assertions for adapter protocol tests.
//!
//! The constructors create valid domain requests with an explicit venue and market product, while
//! the assertions cover the small JSON/header/client-order-id invariants common to adapters. Wire
//! payload fixtures, transport behavior, and exchange-specific semantics remain in each adapter;
//! this crate does not depend on Engine or Apps and is intended only as an adapter dev-dependency.

use arb_domain::{
    AccountInstrument, AccountInstrumentKey, AccountScope, AccountSnapshotRequest, ClientOrderId,
    MarketType, OrderSide, OrderType, PositionSide, SubmitOrder, TimeInForce, Venue,
};
use reqwest::header::HeaderMap;
use rust_decimal::Decimal;
use serde_json::Value;

/// Installs the workspace TLS provider before a test constructs HTTP clients.
pub fn install_tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Builds a minimal account snapshot request for one explicit venue/product pair.
#[must_use]
pub fn account_snapshot_request(venue: Venue, market_type: MarketType) -> AccountSnapshotRequest {
    AccountSnapshotRequest {
        account: AccountScope {
            venue,
            account_id: "0xabc".into(),
        },
        instruments: vec![AccountInstrument {
            key: AccountInstrumentKey {
                market_type,
                instrument: "BTCUSDT".into(),
            },
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
        }],
    }
}

/// Builds a minimal limit order for one explicit venue/product pair.
#[must_use]
pub fn submit_order(venue: Venue, market_type: MarketType) -> SubmitOrder {
    submit_order_with_client_order_id(venue, market_type, "adapter-test-order")
}

/// Builds a minimal limit order while allowing a test to preserve a meaningful client-order-id.
///
/// # Panics
///
/// Panics if the test supplies an invalid domain client order ID.
#[must_use]
pub fn submit_order_with_client_order_id(
    venue: Venue,
    market_type: MarketType,
    client_order_id: &str,
) -> SubmitOrder {
    SubmitOrder {
        order_type: OrderType::Limit,
        quote_quantity: None,
        venue,
        market_type,
        instrument: "BTCUSDT".into(),
        side: OrderSide::Buy,
        position_side: PositionSide::OneWay,
        quantity: Decimal::ONE,
        limit_price: Decimal::from(100),
        time_in_force: TimeInForce::Ioc,
        reduce_only: false,
        client_order_id: ClientOrderId::new(client_order_id)
            .expect("test client order id must use the domain character set"),
    }
}

/// Asserts that a JSON object or JSON pointer contains a field.
///
/// # Panics
///
/// Panics if the field is absent.
pub fn assert_json_field_present(value: &Value, path: &str) {
    assert!(
        json_field(value, path).is_some(),
        "expected JSON field {path}"
    );
}

/// Asserts that a JSON object or JSON pointer does not contain a field.
///
/// # Panics
///
/// Panics if the field is present.
pub fn assert_json_field_absent(value: &Value, path: &str) {
    assert!(
        json_field(value, path).is_none(),
        "unexpected JSON field {path}"
    );
}

/// Asserts that an HTTP header is present, irrespective of its value.
///
/// # Panics
///
/// Panics if the header name is invalid or missing.
pub fn assert_header_present(headers: &HeaderMap, name: &str) {
    let header = name
        .parse::<reqwest::header::HeaderName>()
        .unwrap_or_else(|_| panic!("invalid HTTP header name {name}"));
    assert!(headers.contains_key(header), "expected HTTP header {name}");
}

/// Asserts that an HTTP header is absent.
///
/// # Panics
///
/// Panics if the header name is invalid or present.
pub fn assert_header_absent(headers: &HeaderMap, name: &str) {
    let header = name
        .parse::<reqwest::header::HeaderName>()
        .unwrap_or_else(|_| panic!("invalid HTTP header name {name}"));
    assert!(
        !headers.contains_key(header),
        "unexpected HTTP header {name}"
    );
}

/// Asserts that an HTTP header has the expected UTF-8 value.
///
/// # Panics
///
/// Panics if the name is invalid, the header is missing, or its value differs.
pub fn assert_header_value(headers: &HeaderMap, name: &str, expected: &str) {
    let header = name
        .parse::<reqwest::header::HeaderName>()
        .unwrap_or_else(|_| panic!("invalid HTTP header name {name}"));
    let actual = headers
        .get(header)
        .unwrap_or_else(|| panic!("expected HTTP header {name}"))
        .to_str()
        .unwrap_or_else(|_| panic!("HTTP header {name} is not valid UTF-8"));
    assert_eq!(actual, expected, "unexpected HTTP header value for {name}");
}

/// Asserts that a client order id carries the expected wire prefix.
///
/// # Panics
///
/// Panics if the client order ID lacks the prefix.
pub fn assert_client_order_id_prefix(client_order_id: &ClientOrderId, prefix: &str) {
    assert!(
        client_order_id.as_str().starts_with(prefix),
        "client order id {client_order_id:?} does not start with {prefix:?}"
    );
}

/// Asserts that a prefixed wire id round-trips to the original domain id.
///
/// # Panics
///
/// Panics if removing the prefix fails to recover the client order ID.
pub fn assert_client_order_id_prefix_round_trip(
    client_order_id: &ClientOrderId,
    prefix: &str,
    wire_id: &str,
) {
    assert_eq!(
        wire_id.strip_prefix(prefix),
        Some(client_order_id.as_str()),
        "client order id prefix did not round-trip"
    );
}

fn json_field<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    if path.starts_with('/') {
        value.pointer(path)
    } else {
        value.get(path)
    }
}
