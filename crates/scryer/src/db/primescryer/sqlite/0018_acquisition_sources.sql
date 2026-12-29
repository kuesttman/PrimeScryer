CREATE TABLE ps_acquisition_sources (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    native_ref TEXT NOT NULL,
    name TEXT,
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    position BIGINT NOT NULL CHECK (position >= 0),
    request_limit INTEGER CHECK (request_limit > 0),
    window_seconds INTEGER CHECK (window_seconds > 0),
    max_in_flight INTEGER CHECK (max_in_flight > 0),
    config TEXT,
    secret_ref TEXT,
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision > 0),
    tested_at TEXT CHECK (length(tested_at) = 24),
    test_reason TEXT,
    UNIQUE (kind, native_ref),
    CHECK ((request_limit IS NULL) = (window_seconds IS NULL)),
    CHECK ((tested_at IS NULL) = (test_reason IS NULL))
);

CREATE INDEX ps_acquisition_sources_position_idx ON ps_acquisition_sources (position, id);
CREATE INDEX ps_acquisition_sources_enabled_position_idx ON ps_acquisition_sources (enabled, position, id);
