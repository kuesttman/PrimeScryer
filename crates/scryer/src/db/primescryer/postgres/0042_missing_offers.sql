-- What external programs could fetch for the catalog, as their last complete
-- send listed it. Every send replaces the list, and it is removed once no send
-- completed for 30 days. No address, login or key is kept here.
CREATE TABLE ps_missing_offer_index (
    singleton TEXT NOT NULL PRIMARY KEY CHECK (singleton = 'index'),
    built_at TIMESTAMPTZ NOT NULL,
    received_at TIMESTAMPTZ NOT NULL,
    digest TEXT NOT NULL,
    accepted BIGINT NOT NULL CHECK (accepted >= 0),
    unmatched BIGINT NOT NULL CHECK (unmatched >= 0),
    sources_json TEXT NOT NULL
);

-- offer_id is a hash of the source, the program's own reference and the item,
-- and row_hash one of everything else, so an unchanged row is never rewritten.
-- scope_key is the one ps_missing_priorities uses. Whether the item is still
-- missing is decided by the catalog when the list is read.
CREATE TABLE ps_missing_offers (
    offer_id TEXT NOT NULL PRIMARY KEY,
    source_key TEXT NOT NULL,
    offer_ref TEXT NOT NULL,
    title_id TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    intent TEXT NOT NULL CHECK (intent IN ('MISSING', 'BETTER')),
    doubt TEXT,
    quality_rank BIGINT NOT NULL CHECK (quality_rank >= 0),
    gain TEXT,
    height BIGINT,
    bitrate_kbps BIGINT,
    video_codec TEXT,
    container TEXT,
    language TEXT,
    size_bytes BIGINT,
    duration_ms BIGINT,
    file_name TEXT NOT NULL,
    producer_state TEXT NOT NULL CHECK (producer_state IN ('NONE', 'QUEUED', 'DELIVERED')),
    row_hash TEXT NOT NULL
);

CREATE INDEX ps_idx_missing_offers_title
    ON ps_missing_offers (title_id, intent, scope_key);
