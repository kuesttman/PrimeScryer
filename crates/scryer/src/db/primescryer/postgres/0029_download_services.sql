-- One row per configured service, retained until the operator removes it.
CREATE TABLE ps_download_services (
    id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    key_encrypted TEXT,
    enabled BIGINT NOT NULL CHECK (enabled IN (0, 1)),
    revision TEXT NOT NULL,
    checked_at TIMESTAMPTZ,
    result_code TEXT,
    CHECK (enabled = 0 OR key_encrypted IS NOT NULL)
);
