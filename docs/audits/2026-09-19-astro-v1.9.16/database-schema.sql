-- Astro v1.9.16 final schema, derived by applying migrations 1..10.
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
                , aMaxPos NUMERIC default 0, bMaxPos NUMERIC default 0);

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
                , fee NUMERIC DEFAULT 0);

CREATE TABLE profit (
                    id        INTEGER PRIMARY KEY UNIQUE NOT NULL,
                    pairId    TEXT (32) NOT NULL,
                    coin      TEXT (32) NOT NULL,
                    type      INTEGER,
                    aEx       INTEGER,
                    bEx       INTEGER,
                    value     NUMERIC,
                    ts        INTEGER
                , remark TEXT, startTs INTEGER);

CREATE TABLE schema_version (
                    version INTEGER PRIMARY KEY,
                    applied_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    description TEXT
                );

CREATE INDEX idx_order_pair_status
                    ON [order](pairId, isOpen, status, abEx);

CREATE INDEX idx_profit_pair_ts
                    ON profit(pairId, ts);

CREATE INDEX idx_profit_ts
                    ON profit(ts);
