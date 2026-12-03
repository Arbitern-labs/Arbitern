//! Publishes Binance REST instrument rules and reports malformed rows to the reference store.
//!
//! The metadata pollers provide the watched instruments and decoded response. The `MarketStore`
//! owns retained specs and trading state. Wire parsing and request scheduling belong to callers.

use super::reference_protocol::{InstrumentRows, ReferenceProtocolError};
use adapter_polling::HaltedInstruments;
use arb_domain::{MarketType, ReferenceData, Venue, data_anomaly::DataParseError};
use arb_ports::MarketStoreWriter;
use std::collections::HashSet;

pub(crate) async fn publish_instrument_rules(
    rows: Result<InstrumentRows, ReferenceProtocolError>,
    watched: &HashSet<String>,
    market: MarketType,
    store: &dyn MarketStoreWriter,
    halted: &HaltedInstruments,
) -> Result<bool, ReferenceProtocolError> {
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            let data_error = match error {
                ReferenceProtocolError::Data(data_error) => data_error,
                ReferenceProtocolError::Json(_) => DataParseError::unparseable("exchangeInfo"),
                ReferenceProtocolError::TimestampOutOfRange(_) => {
                    DataParseError::implausible("serverTime")
                }
                error => return Err(error),
            };
            for symbol in watched {
                store
                    .reject_instrument_metadata(Venue::Binance, market, symbol, data_error)
                    .await;
            }
            return Ok(false);
        }
    };

    let mut missing = watched.clone();
    let mut failed = false;
    for (symbol, result) in rows {
        missing.remove(&symbol);
        match result {
            Ok(event) => {
                if let ReferenceData::Instrument(item) = &event {
                    halted.note(item);
                }
                store.write(event).await;
            }
            Err(ReferenceProtocolError::Data(error)) => {
                failed = true;
                store
                    .reject_instrument_metadata(Venue::Binance, market, &symbol, error)
                    .await;
            }
            Err(error) => return Err(error),
        }
    }
    for symbol in missing {
        failed = true;
        store
            .reject_instrument_metadata(
                Venue::Binance,
                market,
                &symbol,
                DataParseError::missing("symbol"),
            )
            .await;
    }
    Ok(!failed)
}
