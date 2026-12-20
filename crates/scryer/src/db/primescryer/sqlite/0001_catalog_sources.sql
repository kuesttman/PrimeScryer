CREATE TABLE ps_catalog_sources (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 120 AND instr(name, char(0)) = 0),
    adapter TEXT NOT NULL, origin TEXT NOT NULL,          -- 'm3u'; 'url' | 'upload'
    url_encrypted TEXT, url_revision INTEGER NOT NULL DEFAULT 0 CHECK (url_revision >= 0),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    network_policy TEXT NOT NULL DEFAULT 'public_only',
    sync_interval_seconds INTEGER NOT NULL DEFAULT 86400 CHECK (sync_interval_seconds BETWEEN 3600 AND 2592000),
    next_sync_at TEXT,
    last_generation INTEGER NOT NULL DEFAULT 0 CHECK (last_generation >= 0),
    last_sync_at TEXT, last_sync_outcome TEXT, last_sync_reason TEXT, last_sync_generation INTEGER,
    last_sync_entries_accepted INTEGER CHECK (last_sync_entries_accepted >= 0),
    last_sync_entries_rejected INTEGER CHECK (last_sync_entries_rejected >= 0),
    archived_at TEXT, archived_by_user_id TEXT, created_by_user_id TEXT,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    CHECK (archived_at IS NULL OR (enabled = 0 AND next_sync_at IS NULL))
);
CREATE UNIQUE INDEX ps_idx_catalog_sources_name ON ps_catalog_sources (name);
CREATE INDEX ps_idx_catalog_sources_due ON ps_catalog_sources (next_sync_at, id)
    WHERE enabled = 1 AND next_sync_at IS NOT NULL;

CREATE TABLE ps_catalog_source_snapshots (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    generation INTEGER NOT NULL CHECK (generation >= 1),
    trigger_source TEXT NOT NULL,                        -- 'schedule' | 'manual' | 'upload'
    status TEXT NOT NULL,                                -- 'building' | 'active' | 'superseded' | 'failed'
    failure_reason TEXT,
    url_revision INTEGER NOT NULL CHECK (url_revision >= 0),
    entries_read INTEGER NOT NULL DEFAULT 0 CHECK (entries_read >= 0), entries_accepted INTEGER NOT NULL DEFAULT 0 CHECK (entries_accepted >= 0),
    entries_rejected INTEGER NOT NULL DEFAULT 0 CHECK (entries_rejected >= 0), rejections_json TEXT NOT NULL DEFAULT '{}' CHECK (length(CAST(rejections_json AS BLOB)) <= 4096),
    duplicate_entries INTEGER NOT NULL DEFAULT 0 CHECK (duplicate_entries >= 0), bytes_read INTEGER NOT NULL DEFAULT 0 CHECK (bytes_read >= 0),
    key_fingerprint TEXT,
    comparison_status TEXT NOT NULL DEFAULT 'pending',   -- 'pending' | 'running' | 'complete' | 'failed'
    comparison_run INTEGER NOT NULL DEFAULT 0 CHECK (comparison_run >= 0), comparison_cursor INTEGER NOT NULL DEFAULT 0 CHECK (comparison_cursor >= 0),
    comparison_policy_version TEXT, comparison_failure_reason TEXT, comparison_completed_at TEXT,
    owned_count INTEGER NOT NULL DEFAULT 0 CHECK (owned_count >= 0), missing_count INTEGER NOT NULL DEFAULT 0 CHECK (missing_count >= 0),
    version_differs_count INTEGER NOT NULL DEFAULT 0 CHECK (version_differs_count >= 0), not_in_catalog_count INTEGER NOT NULL DEFAULT 0 CHECK (not_in_catalog_count >= 0),
    uncertain_count INTEGER NOT NULL DEFAULT 0 CHECK (uncertain_count >= 0),
    offers_purged_at TEXT, started_at TEXT NOT NULL, completed_at TEXT, activated_at TEXT, superseded_at TEXT,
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
    id TEXT PRIMARY KEY NOT NULL,
    snapshot_id TEXT NOT NULL, source_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 1 AND 500000),
    offer_key TEXT NOT NULL CHECK (length(offer_key) = 64),
    key_version INTEGER NOT NULL CHECK (key_version BETWEEN 1 AND 100),
    duplicate_ordinal INTEGER NOT NULL CHECK (duplicate_ordinal BETWEEN 1 AND 64),
    kind TEXT NOT NULL,                                  -- 'movie' | 'episode' | 'unknown'
    title_raw TEXT NOT NULL CHECK (length(title_raw) BETWEEN 1 AND 512 AND instr(title_raw, char(0)) = 0),
    title_normalized TEXT NOT NULL CHECK (length(title_normalized) <= 512 AND instr(title_normalized, char(0)) = 0),
    year INTEGER CHECK (year BETWEEN 1870 AND 2200),
    season_number INTEGER CHECK (season_number BETWEEN 0 AND 9999), episode_number INTEGER CHECK (episode_number BETWEEN 0 AND 99999),
    group_title TEXT CHECK (length(group_title) <= 256 AND instr(group_title, char(0)) = 0),
    tvg_id TEXT CHECK (length(tvg_id) <= 128 AND instr(tvg_id, char(0)) = 0),
    tvg_name TEXT CHECK (length(tvg_name) <= 512 AND instr(tvg_name, char(0)) = 0),
    resolution TEXT CHECK (length(resolution) BETWEEN 1 AND 16 AND resolution NOT GLOB '*[^a-z0-9]*' AND instr(resolution, char(0)) = 0),           -- '480p'…'2160p'
    video_codec TEXT CHECK (length(video_codec) BETWEEN 1 AND 16 AND video_codec NOT GLOB '*[^a-z0-9]*' AND instr(video_codec, char(0)) = 0),    -- 'h264' | 'hevc' | 'av1' | …
    audio_hints_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(audio_hints_json AS BLOB)) <= 512 AND audio_hints_json NOT GLOB '*[^]a-z0-9",[]*' AND instr(audio_hints_json, char(0)) = 0),
    FOREIGN KEY (snapshot_id, source_id) REFERENCES ps_catalog_source_snapshots (id, source_id) ON DELETE CASCADE,
    UNIQUE (snapshot_id, ordinal),
    UNIQUE (snapshot_id, offer_key, duplicate_ordinal),
    UNIQUE (id, snapshot_id)
);
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (snapshot_id, title_normalized, id);

CREATE TABLE ps_catalog_matches (
    offer_id TEXT PRIMARY KEY NOT NULL,
    snapshot_id TEXT NOT NULL,
    comparison_run INTEGER NOT NULL CHECK (comparison_run >= 1),
    offer_key TEXT NOT NULL CHECK (length(offer_key) = 64),   -- copy of ps_catalog_offers.offer_key
    sort_key TEXT NOT NULL,                              -- copy of ps_catalog_offers.title_normalized
    verdict TEXT NOT NULL,                               -- 'owned' | 'missing' | 'version_differs' | 'not_in_catalog' | 'uncertain'
    reason_code TEXT,
    confidence INTEGER NOT NULL CHECK (confidence BETWEEN 0 AND 100),
    target_title_id TEXT, target_episode_id TEXT, target_facet TEXT,
    candidates_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(candidates_json AS BLOB)) <= 768),
    decision TEXT,                                       -- applied: 'accept' | 'reject' | 'ignore'
    in_plan INTEGER NOT NULL CHECK (in_plan IN (0, 1)), in_review INTEGER NOT NULL CHECK (in_review IN (0, 1)),
    policy_version TEXT NOT NULL, computed_at TEXT NOT NULL,
    FOREIGN KEY (offer_id, snapshot_id) REFERENCES ps_catalog_offers (id, snapshot_id) ON DELETE CASCADE,
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL),
    CHECK (in_plan = 0 OR in_review = 0)
);
CREATE INDEX ps_idx_catalog_matches_verdict ON ps_catalog_matches (snapshot_id, verdict, sort_key, offer_id);
CREATE INDEX ps_idx_catalog_matches_plan ON ps_catalog_matches (snapshot_id, sort_key, offer_id) WHERE in_plan = 1;
CREATE INDEX ps_idx_catalog_matches_review ON ps_catalog_matches (snapshot_id, sort_key, offer_id) WHERE in_review = 1;

CREATE TABLE ps_catalog_review_decisions (
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key TEXT NOT NULL CHECK (length(offer_key) = 64),
    key_version INTEGER NOT NULL CHECK (key_version BETWEEN 1 AND 100),
    decision TEXT NOT NULL,                              -- 'accept' | 'reject' | 'ignore'
    target_title_id TEXT, target_episode_id TEXT,
    offer_title TEXT NOT NULL CHECK (length(offer_title) <= 512 AND instr(offer_title, char(0)) = 0),
    decided_by_user_id TEXT NOT NULL, decided_at TEXT NOT NULL,
    PRIMARY KEY (source_id, offer_key),
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL)
);
CREATE INDEX ps_idx_catalog_decisions_recent ON ps_catalog_review_decisions (source_id, decided_at, offer_key);
