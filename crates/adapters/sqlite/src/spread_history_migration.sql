BEGIN IMMEDIATE;

CREATE TABLE IF NOT EXISTS spread_combinations (
    combination_key  TEXT PRIMARY KEY,
    first_json       TEXT NOT NULL,
    second_json      TEXT NOT NULL,
    scale            TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS spread_owners (
    source              TEXT NOT NULL CHECK (source IN ('opportunity', 'hedging')),
    owner_id            TEXT NOT NULL,
    combination_key     TEXT NOT NULL REFERENCES spread_combinations(combination_key),
    key_threshold_bps   TEXT,
    PRIMARY KEY (source, owner_id, combination_key)
);

CREATE INDEX IF NOT EXISTS spread_owners_lookup
    ON spread_owners (source, owner_id);

CREATE TABLE IF NOT EXISTS spread_buckets (
    combination_key  TEXT NOT NULL REFERENCES spread_combinations(combination_key),
    direction        TEXT NOT NULL CHECK (direction IN ('sell_first_buy_second', 'buy_first_sell_second')),
    bucket_start_ns  INTEGER NOT NULL CHECK (bucket_start_ns >= 0),
    open_at_ns       INTEGER NOT NULL CHECK (open_at_ns >= 0),
    close_at_ns      INTEGER NOT NULL CHECK (close_at_ns >= 0),
    open_bps         TEXT NOT NULL,
    high_bps         TEXT NOT NULL,
    low_bps          TEXT NOT NULL,
    close_bps        TEXT NOT NULL,
    sample_count     INTEGER NOT NULL CHECK (sample_count > 0),
    high_at_ns       INTEGER NOT NULL CHECK (high_at_ns >= 0),
    high_snapshot    TEXT NOT NULL,
    low_at_ns        INTEGER NOT NULL CHECK (low_at_ns >= 0),
    low_snapshot     TEXT NOT NULL,
    close_snapshot   TEXT,
    PRIMARY KEY (combination_key, direction, bucket_start_ns)
);

CREATE INDEX IF NOT EXISTS spread_buckets_window
    ON spread_buckets (combination_key, bucket_start_ns);

-- `spread_buckets` is the pre-1m schema.  Keep it immutable as a legacy 5m
-- source so opening an existing database cannot make those buckets appear as
-- 1m data.  All samples recorded after this migration use the table below.
CREATE TABLE IF NOT EXISTS spread_buckets_1m (
    combination_key  TEXT NOT NULL REFERENCES spread_combinations(combination_key),
    direction        TEXT NOT NULL CHECK (direction IN ('sell_first_buy_second', 'buy_first_sell_second')),
    bucket_start_ns  INTEGER NOT NULL CHECK (bucket_start_ns >= 0),
    open_at_ns       INTEGER NOT NULL CHECK (open_at_ns >= 0),
    close_at_ns      INTEGER NOT NULL CHECK (close_at_ns >= 0),
    open_bps         TEXT NOT NULL,
    high_bps         TEXT NOT NULL,
    low_bps          TEXT NOT NULL,
    close_bps        TEXT NOT NULL,
    sample_count     INTEGER NOT NULL CHECK (sample_count > 0),
    high_at_ns       INTEGER NOT NULL CHECK (high_at_ns >= 0),
    high_snapshot    TEXT NOT NULL,
    low_at_ns        INTEGER NOT NULL CHECK (low_at_ns >= 0),
    low_snapshot     TEXT NOT NULL,
    close_snapshot   TEXT,
    PRIMARY KEY (combination_key, direction, bucket_start_ns)
);

CREATE INDEX IF NOT EXISTS spread_buckets_1m_window
    ON spread_buckets_1m (combination_key, bucket_start_ns);

CREATE TABLE IF NOT EXISTS spread_key_points (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    combination_key  TEXT NOT NULL REFERENCES spread_combinations(combination_key),
    direction        TEXT NOT NULL CHECK (direction IN ('sell_first_buy_second', 'buy_first_sell_second')),
    observed_at_ns   INTEGER NOT NULL CHECK (observed_at_ns >= 0),
    spread_bps       TEXT NOT NULL,
    snapshot_json    TEXT NOT NULL,
    UNIQUE (combination_key, direction, observed_at_ns)
);

CREATE INDEX IF NOT EXISTS spread_key_points_window
    ON spread_key_points (combination_key, observed_at_ns);

-- Hourly line rollup for chart queries (>= 1h periods): OHLC only, no BBO snapshots.
-- Written together with each 1m bucket; existing history is backfilled once on open.
CREATE TABLE IF NOT EXISTS spread_buckets_1h (
    combination_key  TEXT NOT NULL REFERENCES spread_combinations(combination_key),
    direction        TEXT NOT NULL CHECK (direction IN ('sell_first_buy_second', 'buy_first_sell_second')),
    bucket_start_ns  INTEGER NOT NULL CHECK (bucket_start_ns >= 0),
    open_at_ns       INTEGER NOT NULL CHECK (open_at_ns >= 0),
    close_at_ns      INTEGER NOT NULL CHECK (close_at_ns >= 0),
    open_bps         TEXT NOT NULL,
    high_bps         TEXT NOT NULL,
    low_bps          TEXT NOT NULL,
    close_bps        TEXT NOT NULL,
    sample_count     INTEGER NOT NULL CHECK (sample_count > 0),
    PRIMARY KEY (combination_key, direction, bucket_start_ns)
);

CREATE INDEX IF NOT EXISTS spread_buckets_1h_window
    ON spread_buckets_1h (combination_key, bucket_start_ns);

CREATE TABLE IF NOT EXISTS spread_rollups (
    name             TEXT PRIMARY KEY,
    completed_at_ns  INTEGER NOT NULL
);

-- Retention prune deletes by time across all combinations; the window indexes above lead with
-- combination_key and cannot serve it, so without these the prune scans whole tables while
-- holding the write lock and concurrent sample batches hit "database is locked".
CREATE INDEX IF NOT EXISTS spread_buckets_prune ON spread_buckets (bucket_start_ns);
CREATE INDEX IF NOT EXISTS spread_buckets_1m_prune ON spread_buckets_1m (bucket_start_ns);
CREATE INDEX IF NOT EXISTS spread_key_points_prune ON spread_key_points (observed_at_ns);
CREATE INDEX IF NOT EXISTS spread_buckets_1h_prune ON spread_buckets_1h (bucket_start_ns);

COMMIT;
