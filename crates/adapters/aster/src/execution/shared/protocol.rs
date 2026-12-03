//! Aster order wire identity helpers shared by execution products.
//!
//! The helper chooses the venue order ID first and the protocol's client order ID fallback second;
//! it does not perform requests, parse responses, or own product lifecycle state.

use arb_domain::OrderLocator;

pub(crate) fn order_identifier(locator: &OrderLocator) -> (&'static str, &str) {
    locator.venue_order_id.as_deref().map_or(
        ("origClientOrderId", locator.client_order_id.as_str()),
        |order_id| ("orderId", order_id),
    )
}

pub(crate) fn submit_response_error(
    order: &arb_domain::SubmitOrder,
    error: arb_ports::OrderExecutionError,
) -> arb_ports::OrderExecutionError {
    use arb_ports::OrderExecutionError;
    match error {
        OrderExecutionError::Transport(detail) | OrderExecutionError::Protocol(detail) => {
            OrderExecutionError::indeterminate(order, detail)
        }
        error => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{ClientOrderId, MarketType, Venue};

    #[test]
    fn order_identifier_prefers_venue_id_and_falls_back_to_client_id() {
        let mut locator = OrderLocator {
            venue: Venue::Aster,
            market_type: MarketType::Spot,
            instrument: "BTCUSDT".into(),
            venue_order_id: Some("42".into()),
            client_order_id: ClientOrderId::new("aster-client").unwrap(),
        };
        assert_eq!(order_identifier(&locator), ("orderId", "42"));
        locator.venue_order_id = None;
        assert_eq!(
            order_identifier(&locator),
            ("origClientOrderId", "aster-client")
        );
    }
}
