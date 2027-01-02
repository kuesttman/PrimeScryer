-- The operator's order of everything content can come from, by kind and by the
-- id of the source on its own screen. Informational: no search or download
-- reads it. Every move rewrites it with the sources that still exist, so it
-- never outgrows them.
CREATE TABLE ps_source_positions (
    kind TEXT NOT NULL,
    native_ref TEXT NOT NULL,
    position BIGINT NOT NULL CHECK (position >= 0),
    PRIMARY KEY (kind, native_ref)
);

-- External programs have no other record. No credential is kept here. Each row
-- stays until the operator removes it, up to a fixed number. server_id names a
-- server that reports to Operations, which may not have reported yet.
CREATE TABLE ps_source_programs (
    id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL,
    enabled BIGINT NOT NULL CHECK (enabled IN (0, 1)),
    valid_until TIMESTAMPTZ,
    server_id TEXT
);
