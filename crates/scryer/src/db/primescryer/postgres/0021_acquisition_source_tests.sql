-- Retain one diagnostic per source. Unlinking it also drops its diagnostic.
CREATE TABLE ps_acquisition_source_tests (
    source_id TEXT PRIMARY KEY NOT NULL REFERENCES ps_acquisition_sources(id) ON DELETE CASCADE,
    indexer_updated_at TIMESTAMPTZ NOT NULL,
    parent_updated_at TIMESTAMPTZ,
    test_status TEXT NOT NULL CHECK (test_status IN (
        'REACHABLE', 'CREDENTIAL_REJECTED', 'UNREACHABLE', 'INVALID_RESPONSE', 'RATE_LIMITED'
    )),
    tested_at TIMESTAMPTZ NOT NULL,
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    capabilities TEXT NOT NULL
);
