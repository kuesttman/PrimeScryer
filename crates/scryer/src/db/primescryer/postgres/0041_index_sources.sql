-- Index sites the operator registered, at most 50 and kept until removed.
-- base_url holds no credential. The password is sealed together with it.
CREATE TABLE ps_index_sources (
    id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    base_url TEXT NOT NULL UNIQUE,
    password_encrypted TEXT,
    revision TEXT NOT NULL,
    checked_at TIMESTAMPTZ,
    result_code TEXT,
    item_count BIGINT
);
