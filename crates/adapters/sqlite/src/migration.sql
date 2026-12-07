BEGIN IMMEDIATE;

CREATE TABLE IF NOT EXISTS ledger_events (
    sequence         INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id         TEXT NOT NULL UNIQUE,
    kind             TEXT NOT NULL,
    venue            TEXT NOT NULL,
    account_id       TEXT NOT NULL,
    market_type      TEXT NOT NULL,
    instrument       TEXT,
    order_id         TEXT,
    fill_id          TEXT,
    client_order_id  TEXT,
    occurred_at_ns   INTEGER NOT NULL CHECK (occurred_at_ns >= 0),
    recorded_at_ns   INTEGER NOT NULL CHECK (recorded_at_ns >= 0),
    source           TEXT NOT NULL,
    payload_json     TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS order_identities (
    venue          TEXT NOT NULL,
    account_id     TEXT NOT NULL,
    order_id       TEXT NOT NULL,
    first_sequence INTEGER NOT NULL,
    PRIMARY KEY (venue, account_id, order_id)
);

CREATE TABLE IF NOT EXISTS fill_identities (
    venue          TEXT NOT NULL,
    account_id     TEXT NOT NULL,
    fill_id        TEXT NOT NULL,
    first_sequence INTEGER NOT NULL,
    PRIMARY KEY (venue, account_id, fill_id)
);

DROP INDEX IF EXISTS ledger_events_order_ack_identity;
CREATE UNIQUE INDEX IF NOT EXISTS ledger_events_order_ack_product_identity
    ON ledger_events (venue, account_id, market_type, instrument, order_id)
    WHERE kind = 'exchange_acknowledgement';

-- Native trade ids are scoped by Binance product/instrument; Spot and UM can reuse the number.
-- Drop the pre-product index from older databases before installing the correctly scoped one.
DROP INDEX IF EXISTS ledger_events_fill_identity;

CREATE UNIQUE INDEX IF NOT EXISTS ledger_events_fill_product_identity
    ON ledger_events (venue, account_id, market_type, instrument, fill_id)
    WHERE kind = 'fill';

CREATE INDEX IF NOT EXISTS ledger_events_replay_window
    ON ledger_events (venue, account_id, occurred_at_ns, sequence);

CREATE INDEX IF NOT EXISTS ledger_events_order_audit
    ON ledger_events (venue, account_id, order_id, sequence);

CREATE INDEX IF NOT EXISTS ledger_events_client_order_audit
    ON ledger_events (venue, account_id, client_order_id, sequence);

CREATE INDEX IF NOT EXISTS ledger_events_fill_audit
    ON ledger_events (venue, account_id, fill_id, sequence);

CREATE TABLE IF NOT EXISTS pair_definitions (
    id             TEXT PRIMARY KEY,
    kind           TEXT NOT NULL,
    created_at_ns  INTEGER NOT NULL CHECK (created_at_ns >= 0),
    payload_json   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS pair_definitions_created
    ON pair_definitions (created_at_ns, id);

-- Last-known-good public pair metadata. Refreshes only upsert rows actually returned by a venue;
-- an omitted row is retained because catalog absence is not a trading-state signal.
CREATE TABLE IF NOT EXISTS pair_catalog_entries (
    identity         TEXT PRIMARY KEY,
    venue            TEXT NOT NULL,
    market_type      TEXT NOT NULL,
    instrument       TEXT NOT NULL,
    name             TEXT NOT NULL,
    refreshed_at_ms  INTEGER NOT NULL CHECK (refreshed_at_ms >= 0),
    payload_json     TEXT NOT NULL,
    UNIQUE (venue, market_type, instrument)
);

CREATE INDEX IF NOT EXISTS pair_catalog_entries_search
    ON pair_catalog_entries (venue, market_type, name, instrument);

CREATE TABLE IF NOT EXISTS pair_targets (
    definition_id  TEXT PRIMARY KEY REFERENCES pair_definitions(id),
    revision       INTEGER NOT NULL CHECK (revision >= 0),
    updated_at_ns  INTEGER NOT NULL CHECK (updated_at_ns >= 0),
    payload_json   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS pair_definition_tombstones (
    id             TEXT PRIMARY KEY,
    deleted_at_ns  INTEGER NOT NULL CHECK (deleted_at_ns >= 0)
);

-- Strategy, Metric, Threshold, and Hedging resource model. The old pair_* tables remain untouched for operator recovery, but
-- are not semantically migrated because the former entry/exit state machine is not equivalent to
-- a Strategy expression plus Hedging target.
CREATE TABLE IF NOT EXISTS strategies (
    id            TEXT PRIMARY KEY,
    payload_json  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS metrics (
    id            TEXT PRIMARY KEY,
    payload_json  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS thresholds (
    id            TEXT PRIMARY KEY,
    payload_json  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS coin_name_mappings (
    id             TEXT PRIMARY KEY,
    venue          TEXT NOT NULL,
    kind           TEXT NOT NULL CHECK (kind IN ('spot', 'contract')),
    original_name  TEXT NOT NULL,
    unified_name   TEXT NOT NULL,
    payload_json   TEXT NOT NULL,
    UNIQUE (venue, kind, original_name COLLATE NOCASE),
    UNIQUE (venue, kind, unified_name COLLATE NOCASE)
);

CREATE TABLE IF NOT EXISTS hedgings (
    id                 TEXT PRIMARY KEY,
    display_name       TEXT NOT NULL,
    long_key           TEXT NOT NULL,
    short_key          TEXT NOT NULL,
    keyword            TEXT NOT NULL,
    status             TEXT NOT NULL CHECK (status IN ('disabled', 'reduce-only', 'running')),
    strategy           TEXT NOT NULL REFERENCES strategies(id),
    created_at_ns      INTEGER NOT NULL CHECK (created_at_ns >= 0),
    written_notional   TEXT,
    settings_revision  INTEGER NOT NULL DEFAULT 0 CHECK (settings_revision >= 0),
    payload_json       TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS card_command_receipts (
    token_id     TEXT NOT NULL,
    key          TEXT NOT NULL,
    command_id   TEXT NOT NULL UNIQUE,
    fingerprint  TEXT NOT NULL,
    revision     INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (token_id, key)
);

CREATE INDEX IF NOT EXISTS card_command_receipts_expiry
    ON card_command_receipts (expires_at_ms);

-- Opening cards cannot duplicate a combination. Explicit closes must remain available even
-- when another card uses the same pair; ordinary control writes still validate active conflicts.
DROP INDEX IF EXISTS hedgings_active_long;
DROP INDEX IF EXISTS hedgings_active_short;
DROP INDEX IF EXISTS hedgings_active_combination;
CREATE UNIQUE INDEX IF NOT EXISTS hedgings_running_combination
    ON hedgings (long_key, short_key, strategy)
    WHERE status = 'running';

CREATE INDEX IF NOT EXISTS hedgings_created
    ON hedgings (created_at_ns DESC, id);

CREATE TABLE IF NOT EXISTS hedging_execution_settings (
    hedging_id    TEXT PRIMARY KEY REFERENCES hedgings(id) ON DELETE CASCADE,
    payload_json  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS control_migrations (
    id TEXT PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS adjustments (
    id            TEXT PRIMARY KEY,
    hedging       TEXT NOT NULL,
    strategy      TEXT,
    timestamp_ns  INTEGER NOT NULL CHECK (timestamp_ns >= 0),
    payload_json  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS adjustments_hedging_timestamp
    ON adjustments (hedging, timestamp_ns DESC, id DESC);

CREATE INDEX IF NOT EXISTS adjustments_timestamp
    ON adjustments (timestamp_ns DESC, id DESC);

CREATE TABLE IF NOT EXISTS episodes (
    id             TEXT PRIMARY KEY,
    hedging        TEXT NOT NULL,
    status         TEXT NOT NULL CHECK (status IN ('open', 'settling', 'closed')),
    open_time_ns   INTEGER NOT NULL CHECK (open_time_ns >= 0),
    close_time_ns  INTEGER,
    payload_json   TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS episodes_hedging_open
    ON episodes (hedging)
    WHERE status = 'open';

CREATE INDEX IF NOT EXISTS episodes_hedging
    ON episodes (hedging, open_time_ns DESC, id DESC);

CREATE INDEX IF NOT EXISTS episodes_open_time
    ON episodes (open_time_ns DESC, id DESC);

CREATE TABLE IF NOT EXISTS episode_fills (
    event_id       TEXT PRIMARY KEY,
    episode_id     TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    timestamp_ns   INTEGER NOT NULL CHECK (timestamp_ns >= 0),
    payload_json   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS episode_fills_episode_timestamp
    ON episode_fills (episode_id, timestamp_ns DESC, event_id DESC);

CREATE TABLE IF NOT EXISTS episode_fundings (
    event_id       TEXT PRIMARY KEY,
    episode_id     TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    timestamp_ns   INTEGER NOT NULL CHECK (timestamp_ns >= 0),
    payload_json   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS episode_fundings_episode_timestamp
    ON episode_fundings (episode_id, timestamp_ns DESC, event_id DESC);

CREATE TABLE IF NOT EXISTS hedging_forced_reductions (
    event_id       TEXT PRIMARY KEY,
    hedging        TEXT NOT NULL,
    timestamp_ns   INTEGER NOT NULL CHECK (timestamp_ns >= 0),
    payload_json   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS hedging_forced_reductions_hedging_timestamp
    ON hedging_forced_reductions (hedging, timestamp_ns DESC, event_id DESC);

CREATE TABLE IF NOT EXISTS access_tokens (
    id               TEXT PRIMARY KEY,
    alias            TEXT NOT NULL UNIQUE,
    token_hash       TEXT NOT NULL UNIQUE,
    scopes_json      TEXT NOT NULL,
    grants_json      TEXT NOT NULL DEFAULT '{}',
    created_at_ns    INTEGER NOT NULL CHECK (created_at_ns >= 0),
    last_used_at_ns  INTEGER CHECK (last_used_at_ns IS NULL OR last_used_at_ns >= created_at_ns)
);

CREATE INDEX IF NOT EXISTS access_tokens_created
    ON access_tokens (created_at_ns DESC, id DESC);

CREATE TABLE IF NOT EXISTS logs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp   INTEGER NOT NULL CHECK (timestamp >= 0),
    level       TEXT NOT NULL CHECK (level IN ('fatal', 'error', 'warn', 'info', 'debug', 'trace')),
    event       TEXT NOT NULL,
    trace       TEXT,
    message     TEXT NOT NULL,
    data_json   TEXT
);

CREATE INDEX IF NOT EXISTS logs_timestamp
    ON logs (timestamp DESC, id DESC);

CREATE TRIGGER IF NOT EXISTS ledger_events_immutable_update
BEFORE UPDATE ON ledger_events
BEGIN
    SELECT RAISE(ABORT, 'ledger_events is append-only');
END;

CREATE TRIGGER IF NOT EXISTS ledger_events_immutable_delete
BEFORE DELETE ON ledger_events
BEGIN
    SELECT RAISE(ABORT, 'ledger_events is append-only');
END;

CREATE TRIGGER IF NOT EXISTS order_identities_immutable_update
BEFORE UPDATE ON order_identities
BEGIN
    SELECT RAISE(ABORT, 'order_identities is append-only');
END;

CREATE TRIGGER IF NOT EXISTS order_identities_immutable_delete
BEFORE DELETE ON order_identities
BEGIN
    SELECT RAISE(ABORT, 'order_identities is append-only');
END;

CREATE TRIGGER IF NOT EXISTS fill_identities_immutable_update
BEFORE UPDATE ON fill_identities
BEGIN
    SELECT RAISE(ABORT, 'fill_identities is append-only');
END;

CREATE TRIGGER IF NOT EXISTS fill_identities_immutable_delete
BEFORE DELETE ON fill_identities
BEGIN
    SELECT RAISE(ABORT, 'fill_identities is append-only');
END;

CREATE TRIGGER IF NOT EXISTS adjustments_immutable_update
BEFORE UPDATE ON adjustments
BEGIN
    SELECT RAISE(ABORT, 'adjustments is append-only');
END;

CREATE TRIGGER IF NOT EXISTS adjustments_immutable_delete
BEFORE DELETE ON adjustments
BEGIN
    SELECT RAISE(ABORT, 'adjustments is append-only');
END;

CREATE TRIGGER IF NOT EXISTS hedging_forced_reductions_immutable_update
BEFORE UPDATE ON hedging_forced_reductions
BEGIN
    SELECT RAISE(ABORT, 'hedging_forced_reductions is append-only');
END;

CREATE TRIGGER IF NOT EXISTS hedging_forced_reductions_immutable_delete
BEFORE DELETE ON hedging_forced_reductions
BEGIN
    SELECT RAISE(ABORT, 'hedging_forced_reductions is append-only');
END;

PRAGMA user_version = 11;

CREATE TABLE IF NOT EXISTS card_funding_snapshot (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS self_check_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS self_check_runs (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    payload_json TEXT NOT NULL
);

-- 部署机器资源采样（每分钟一条，最多保留 7 天）；读不到的项为 NULL。
CREATE TABLE IF NOT EXISTS host_metrics (
    at_ms       INTEGER PRIMARY KEY,
    cpu_percent REAL,
    mem_used    INTEGER,
    mem_total   INTEGER,
    disk_used   INTEGER,
    disk_total  INTEGER
);

COMMIT;

-- Mutable card projections never replace immutable exchange facts.
CREATE TABLE IF NOT EXISTS card_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    payload_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS card_state (
    hedging_id TEXT PRIMARY KEY REFERENCES hedgings(id) ON DELETE CASCADE,
    payload_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS card_profits (
    id TEXT PRIMARY KEY,
    hedging_id TEXT NOT NULL REFERENCES hedgings(id) ON DELETE CASCADE,
    created_at_ms INTEGER NOT NULL,
    payload_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS card_profits_card ON card_profits(hedging_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS plugins (
    id TEXT PRIMARY KEY NOT NULL,
    version TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    installed_at INTEGER NOT NULL,
    settings_json TEXT NOT NULL,
    approval_json TEXT NOT NULL,
    token_id TEXT UNIQUE NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('bundled', 'uploaded'))
) STRICT;
