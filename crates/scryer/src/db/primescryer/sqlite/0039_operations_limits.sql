CREATE TABLE ps_operations_limits (
    singleton TEXT NOT NULL PRIMARY KEY CHECK (singleton = 'limits'),
    settings_json TEXT NOT NULL
);

CREATE TABLE ps_external_servers (
    server_id TEXT NOT NULL PRIMARY KEY,
    snapshot_json TEXT NOT NULL
);

-- One bounded breakdown per local day. The first nonzero checkpoint of
-- a day prunes days older than the last 30 (including the current day).
CREATE TABLE ps_external_drive_daily (
    usage_day TEXT NOT NULL PRIMARY KEY,
    by_kind_json TEXT NOT NULL
);

-- Active run high-water marks travel with the same transaction as the
-- daily breakdown. They survive midnight, unlike the daily byte totals.
CREATE TABLE ps_external_drive_counters (
    singleton TEXT NOT NULL PRIMARY KEY CHECK (singleton = 'active'),
    counters_json TEXT NOT NULL
);
