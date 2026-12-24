ALTER TABLE ps_catalog_sources ADD COLUMN acquisition_enabled INTEGER NOT NULL DEFAULT 0
    CHECK (acquisition_enabled IN (0, 1));
ALTER TABLE ps_catalog_sources ADD COLUMN acquisition_connections INTEGER NOT NULL DEFAULT 1
    CHECK (acquisition_connections BETWEEN 1 AND 50);

-- The link survives snapshot pruning and the upstream catalog's migrations.
-- Only the source is a foreign key. No playlist URL or URL component is kept.
CREATE TABLE ps_catalog_offer_downloads (
    download_id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    source_id TEXT COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id),
    snapshot_id TEXT COLLATE "C" NOT NULL,
    offer_id TEXT COLLATE "C" NOT NULL,
    offer_key TEXT COLLATE "C" NOT NULL CHECK (length(offer_key) = 64),
    offer_key_version BIGINT NOT NULL CHECK (offer_key_version > 0),
    target_title_id TEXT COLLATE "C" NOT NULL,
    target_episode_ids TEXT NOT NULL,
    target_scope_key TEXT COLLATE "C" NOT NULL CHECK (length(target_scope_key) = 64),
    output_stem TEXT NOT NULL CHECK (length(output_stem) BETWEEN 1 AND 160),
    requested_at TIMESTAMPTZ NOT NULL,
    closed_at TIMESTAMPTZ,
    failure_reason TEXT,
    CHECK (closed_at IS NOT NULL OR failure_reason IS NULL)
);

CREATE UNIQUE INDEX ps_idx_offer_downloads_open_target
    ON ps_catalog_offer_downloads (source_id, offer_key_version, offer_key, target_title_id, target_scope_key)
    WHERE closed_at IS NULL;
CREATE INDEX ps_idx_offer_downloads_open_source
    ON ps_catalog_offer_downloads (source_id, requested_at, download_id)
    WHERE closed_at IS NULL;
-- Closed requests follow history retention. Open requests are never pruned.
CREATE INDEX ps_idx_offer_downloads_closed_history
    ON ps_catalog_offer_downloads (closed_at, download_id)
    WHERE closed_at IS NOT NULL;
