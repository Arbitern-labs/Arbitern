//! Aster execution helpers shared by Spot and Futures order products.
//!
//! This module exposes only stateless wire identity helpers; product-specific validation,
//! execution, recovery, and history behavior remains in the adjacent product modules.

pub(crate) mod open_orders;
mod protocol;

pub(crate) use protocol::{order_identifier, submit_response_error};
