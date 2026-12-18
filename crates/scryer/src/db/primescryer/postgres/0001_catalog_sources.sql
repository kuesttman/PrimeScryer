CREATE TABLE ps_catalog_sources (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    name text COLLATE "C" NOT NULL CHECK (length(name) BETWEEN 1 AND 120),
    adapter text NOT NULL, origin text NOT NULL,
    url_encrypted text, url_revision bigint NOT NULL DEFAULT 0 CHECK (url_revision >= 0),
    enabled smallint NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    network_policy text NOT NULL DEFAULT 'public_only',
    sync_interval_seconds integer NOT NULL DEFAULT 86400 CHECK (sync_interval_seconds BETWEEN 3600 AND 2592000),
    next_sync_at timestamptz,
    last_generation bigint NOT NULL DEFAULT 0 CHECK (last_generation >= 0),
    last_sync_at timestamptz, last_sync_outcome text, last_sync_reason text, last_sync_generation bigint,
    last_sync_entries_accepted bigint CHECK (last_sync_entries_accepted >= 0),
    last_sync_entries_rejected bigint CHECK (last_sync_entries_rejected >= 0),
    archived_at timestamptz, archived_by_user_id text, created_by_user_id text,
    created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL,
    CHECK (archived_at IS NULL OR (enabled = 0 AND next_sync_at IS NULL))
);
CREATE UNIQUE INDEX ps_idx_catalog_sources_name ON ps_catalog_sources (name);
CREATE INDEX ps_idx_catalog_sources_due ON ps_catalog_sources (next_sync_at, id)
    WHERE enabled = 1 AND next_sync_at IS NOT NULL;

CREATE TABLE ps_catalog_source_snapshots (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    source_id text COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation >= 1),
    trigger_source text NOT NULL,
    status text NOT NULL,
    failure_reason text,
    url_revision bigint NOT NULL CHECK (url_revision >= 0),
    entries_read bigint NOT NULL DEFAULT 0 CHECK (entries_read >= 0), entries_accepted bigint NOT NULL DEFAULT 0 CHECK (entries_accepted >= 0),
    entries_rejected bigint NOT NULL DEFAULT 0 CHECK (entries_rejected >= 0), rejections_json text NOT NULL DEFAULT '{}' CHECK (octet_length(rejections_json) <= 4096),
    duplicate_entries bigint NOT NULL DEFAULT 0 CHECK (duplicate_entries >= 0), bytes_read bigint NOT NULL DEFAULT 0 CHECK (bytes_read >= 0),
    key_fingerprint text,
    comparison_status text NOT NULL DEFAULT 'pending',
    comparison_run bigint NOT NULL DEFAULT 0 CHECK (comparison_run >= 0), comparison_cursor bigint NOT NULL DEFAULT 0 CHECK (comparison_cursor >= 0),
    comparison_policy_version text, comparison_failure_reason text, comparison_completed_at timestamptz,
    owned_count bigint NOT NULL DEFAULT 0 CHECK (owned_count >= 0), missing_count bigint NOT NULL DEFAULT 0 CHECK (missing_count >= 0),
    version_differs_count bigint NOT NULL DEFAULT 0 CHECK (version_differs_count >= 0), not_in_catalog_count bigint NOT NULL DEFAULT 0 CHECK (not_in_catalog_count >= 0),
    uncertain_count bigint NOT NULL DEFAULT 0 CHECK (uncertain_count >= 0),
    offers_purged_at timestamptz, started_at timestamptz NOT NULL, completed_at timestamptz,
    activated_at timestamptz, superseded_at timestamptz,
    UNIQUE (source_id, generation),
    UNIQUE (id, source_id)
);
CREATE UNIQUE INDEX ps_idx_catalog_snapshots_one_active
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'active';
CREATE UNIQUE INDEX ps_idx_catalog_snapshots_one_building
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'building';
CREATE INDEX ps_idx_catalog_snapshots_to_purge ON ps_catalog_source_snapshots (source_id, generation)
    WHERE offers_purged_at IS NULL AND status IN ('superseded', 'failed');

CREATE TABLE ps_catalog_offers (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    snapshot_id text COLLATE "C" NOT NULL, source_id text COLLATE "C" NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal BETWEEN 1 AND 500000),
    offer_key text COLLATE "C" NOT NULL CHECK (length(offer_key) = 64),
    key_version integer NOT NULL CHECK (key_version BETWEEN 1 AND 100),
    duplicate_ordinal integer NOT NULL CHECK (duplicate_ordinal BETWEEN 1 AND 64),
    kind text NOT NULL,
    title_raw text NOT NULL CHECK (length(title_raw) BETWEEN 1 AND 512),
    title_normalized text COLLATE "C" NOT NULL CHECK (length(title_normalized) <= 512),
    year integer CHECK (year BETWEEN 1870 AND 2200),
    season_number integer CHECK (season_number BETWEEN 0 AND 9999), episode_number integer CHECK (episode_number BETWEEN 0 AND 99999),
    group_title text CHECK (length(group_title) <= 256),
    tvg_id text CHECK (length(tvg_id) <= 128),
    tvg_name text CHECK (length(tvg_name) <= 512),
    resolution text CHECK (resolution ~ '^[a-z0-9]{1,16}$'), video_codec text CHECK (video_codec ~ '^[a-z0-9]{1,16}$'),
    audio_hints_json text NOT NULL DEFAULT '[]' CHECK (octet_length(audio_hints_json) <= 512 AND audio_hints_json ~ '^[]["a-z0-9,]*$'),
    FOREIGN KEY (snapshot_id, source_id) REFERENCES ps_catalog_source_snapshots (id, source_id) ON DELETE CASCADE,
    UNIQUE (snapshot_id, ordinal),
    UNIQUE (snapshot_id, offer_key, duplicate_ordinal),
    UNIQUE (id, snapshot_id)
);
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (snapshot_id, title_normalized, id);

CREATE TABLE ps_catalog_matches (
    offer_id text COLLATE "C" PRIMARY KEY NOT NULL,
    snapshot_id text COLLATE "C" NOT NULL,
    comparison_run bigint NOT NULL CHECK (comparison_run >= 1),
    offer_key text COLLATE "C" NOT NULL CHECK (length(offer_key) = 64),
    sort_key text COLLATE "C" NOT NULL,
    verdict text COLLATE "C" NOT NULL,
    reason_code text,
    confidence smallint NOT NULL CHECK (confidence BETWEEN 0 AND 100),
    target_title_id text, target_episode_id text, target_facet text,
    candidates_json text NOT NULL DEFAULT '[]' CHECK (octet_length(candidates_json) <= 768),
    decision text,
    in_plan smallint NOT NULL CHECK (in_plan IN (0, 1)), in_review smallint NOT NULL CHECK (in_review IN (0, 1)),
    policy_version text NOT NULL, computed_at timestamptz NOT NULL,
    FOREIGN KEY (offer_id, snapshot_id) REFERENCES ps_catalog_offers (id, snapshot_id) ON DELETE CASCADE,
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL),
    CHECK (in_plan = 0 OR in_review = 0)
);
CREATE INDEX ps_idx_catalog_matches_verdict ON ps_catalog_matches (snapshot_id, verdict, sort_key, offer_id);
CREATE INDEX ps_idx_catalog_matches_plan ON ps_catalog_matches (snapshot_id, sort_key, offer_id) WHERE in_plan = 1;
CREATE INDEX ps_idx_catalog_matches_review ON ps_catalog_matches (snapshot_id, sort_key, offer_id) WHERE in_review = 1;

CREATE TABLE ps_catalog_review_decisions (
    source_id text COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key text COLLATE "C" NOT NULL CHECK (length(offer_key) = 64),
    key_version integer NOT NULL CHECK (key_version BETWEEN 1 AND 100),
    decision text NOT NULL,
    target_title_id text, target_episode_id text,
    offer_title text NOT NULL CHECK (length(offer_title) <= 512),
    decided_by_user_id text NOT NULL, decided_at timestamptz NOT NULL,
    PRIMARY KEY (source_id, offer_key),
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL)
);
CREATE INDEX ps_idx_catalog_decisions_recent ON ps_catalog_review_decisions (source_id, decided_at, offer_key);
