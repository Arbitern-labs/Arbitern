-- Astro v1.9.16 database/migrations.jsc: decoded public schema literals.
-- Ordered migrations; run once on an empty database. No user/account data.

-- Migration 1
CREATE TABLE IF NOT EXISTS schema_version (
                    version INTEGER PRIMARY KEY,
                    applied_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    description TEXT
                );
                CREATE TABLE coinPair (
                    id  TEXT (32) PRIMARY KEY UNIQUE NOT NULL,
                    type              INTEGER,
                    coin              TEXT (32) NOT NULL,
                    aEx               INTEGER,
                    bEx               INTEGER,
                    open              NUMERIC,
                    close             NUMERIC,
                    startAt           INTEGER,
                    isActive          INTEGER,
                    maxValue          INTEGER,
                    leverage          TEXT (16) NOT NULL,
                    minOrderValue     INTEGER,
                    maxOrderValue     INTEGER,
                    aExPosition       NUMERIC,
                    bExPosition      NUMERIC,
                    avgOpenAExPrice           NUMERIC,
                    avgOpenBExPrice           NUMERIC,
                    avgCloseAExPrice          NUMERIC,
                    avgCloseBExPrice          NUMERIC,
                    profit                    NUMERIC,
                    positionTs                INTEGER,
                    calcAvgTs                 INTEGER
                );
                CREATE TABLE [order] (
                    id        TEXT (32) PRIMARY KEY UNIQUE NOT NULL,
                    pairId    TEXT (32) NOT NULL,
                    coin      TEXT (32) NOT NULL,
                    isOpen    INTEGER,
                    type      INTEGER,
                    abEx      INTEGER,
                    exchange  INTEGER,
                    coinSize  NUMERIC,
                    price     NUMERIC,
                    status    INTEGER,
                    ts        INTEGER
                );

-- Migration 2
CREATE TABLE profit (
                    id        INTEGER PRIMARY KEY UNIQUE NOT NULL,
                    pairId    TEXT (32) NOT NULL,
                    coin      TEXT (32) NOT NULL,
                    type      INTEGER,
                    aEx       INTEGER,
                    bEx       INTEGER,
                    value     NUMERIC,
                    ts        INTEGER
                );

-- Migration 3
ALTER TABLE coinPair ADD COLUMN gridCount INTEGER DEFAULT 0;
                ALTER TABLE coinPair ADD COLUMN buyIndex INTEGER DEFAULT 0;
                ALTER TABLE [order] ADD COLUMN gridIndex INTEGER DEFAULT 0;

-- Migration 4
ALTER TABLE coinPair DROP COLUMN buyIndex;

-- Migration 5
ALTER TABLE [order] ADD COLUMN fee NUMERIC DEFAULT 0;

-- Migration 6
ALTER TABLE profit ADD COLUMN remark TEXT;

-- Migration 7
ALTER TABLE coinPair ADD COLUMN aMaxPos NUMERIC default 0;
                ALTER TABLE coinPair ADD COLUMN bMaxPos NUMERIC default 0;

-- Migration 8
ALTER TABLE coinPair DROP COLUMN gridCount;
                ALTER TABLE [order] DROP COLUMN gridIndex;

-- Migration 9
CREATE INDEX IF NOT EXISTS idx_order_pair_status
                    ON [order](pairId, isOpen, status, abEx);
                CREATE INDEX IF NOT EXISTS idx_profit_ts
                    ON profit(ts);
                CREATE INDEX IF NOT EXISTS idx_profit_pair_ts
                    ON profit(pairId, ts);

-- Migration 10
ALTER TABLE profit ADD COLUMN startTs INTEGER;
