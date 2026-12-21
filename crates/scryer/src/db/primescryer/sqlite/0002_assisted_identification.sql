CREATE TABLE ps_identify_budgets (
    budget_id TEXT PRIMARY KEY NOT NULL,
    parent_budget_id TEXT REFERENCES ps_identify_budgets(budget_id) DEFERRABLE INITIALLY DEFERRED,
    cap_usd_micros INTEGER NOT NULL CHECK (cap_usd_micros >= 0 AND typeof(cap_usd_micros) = 'integer'),
    spent_usd_micros INTEGER NOT NULL DEFAULT 0 CHECK (spent_usd_micros >= 0 AND typeof(spent_usd_micros) = 'integer'),
    reserved_usd_micros INTEGER NOT NULL DEFAULT 0 CHECK (reserved_usd_micros >= 0 AND typeof(reserved_usd_micros) = 'integer'),
    uncertain_usd_micros INTEGER NOT NULL DEFAULT 0 CHECK (uncertain_usd_micros >= 0 AND typeof(uncertain_usd_micros) = 'integer'),
    overrun_usd_micros INTEGER NOT NULL DEFAULT 0 CHECK (overrun_usd_micros >= 0 AND typeof(overrun_usd_micros) = 'integer'),
    updated_at TEXT NOT NULL,
    CHECK (parent_budget_id <> budget_id)
);

CREATE TABLE ps_identify_runs (
    id TEXT PRIMARY KEY NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('scan_assist', 'lab_dry_run', 'benchmark')),
    budget_id TEXT NOT NULL REFERENCES ps_identify_budgets(budget_id) ON DELETE RESTRICT,
    library_id TEXT,
    facet TEXT NOT NULL CHECK (facet IN ('movie', 'series', 'anime')),
    scope_root_hash TEXT NOT NULL CHECK (length(scope_root_hash) = 64 AND scope_root_hash NOT GLOB '*[^0-9a-f]*' AND instr(scope_root_hash, char(0)) = 0),
    status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'budget_stopped', 'failed', 'cancelled')),
    items_total INTEGER NOT NULL DEFAULT 0 CHECK (items_total >= 0 AND typeof(items_total) = 'integer'),
    items_deterministic INTEGER NOT NULL DEFAULT 0 CHECK (items_deterministic >= 0 AND typeof(items_deterministic) = 'integer'),
    items_suggested_high INTEGER NOT NULL DEFAULT 0 CHECK (items_suggested_high >= 0 AND typeof(items_suggested_high) = 'integer'),
    items_suggested_review INTEGER NOT NULL DEFAULT 0 CHECK (items_suggested_review >= 0 AND typeof(items_suggested_review) = 'integer'),
    items_manual INTEGER NOT NULL DEFAULT 0 CHECK (items_manual >= 0 AND typeof(items_manual) = 'integer'),
    failure_reason TEXT,
    started_at TEXT NOT NULL,
    completed_at TEXT,
    CHECK ((library_id IS NOT NULL) = (mode = 'scan_assist'))
);

CREATE TABLE ps_identify_budget_reservations (
    reservation_id TEXT PRIMARY KEY NOT NULL,
    budget_id TEXT NOT NULL REFERENCES ps_identify_budgets(budget_id) ON DELETE RESTRICT,
    run_id TEXT NOT NULL,
    dossier_hash TEXT NOT NULL CHECK (length(dossier_hash) = 64 AND dossier_hash NOT GLOB '*[^0-9a-f]*' AND instr(dossier_hash, char(0)) = 0),
    model_id TEXT NOT NULL,
    attempt_kind TEXT NOT NULL CHECK (attempt_kind IN ('primary', 'retry', 'repair')),
    max_cost_usd_micros INTEGER NOT NULL CHECK (max_cost_usd_micros >= 0 AND typeof(max_cost_usd_micros) = 'integer'),
    actual_cost_usd_micros INTEGER CHECK (actual_cost_usd_micros IS NULL OR (actual_cost_usd_micros >= 0 AND typeof(actual_cost_usd_micros) = 'integer')),
    status TEXT NOT NULL CHECK (status IN ('reserved', 'settled', 'released', 'uncertain_pending_reconcile')),
    provider_request_id TEXT,
    created_at TEXT NOT NULL,
    settled_at TEXT
);

CREATE TABLE ps_identify_dossiers (
    id TEXT PRIMARY KEY NOT NULL,
    run_id TEXT NOT NULL REFERENCES ps_identify_runs(id) ON DELETE RESTRICT,
    library_id TEXT,
    scan_session_id TEXT,
    item_key TEXT NOT NULL CHECK (length(item_key) = 64 AND item_key NOT GLOB '*[^0-9a-f]*' AND instr(item_key, char(0)) = 0),
    logical_item_key TEXT NOT NULL,
    pending_import_id TEXT,
    scope TEXT NOT NULL CHECK (scope IN ('file', 'folder')),
    facet_hint TEXT NOT NULL CHECK (facet_hint IN ('movie', 'series', 'anime', 'unknown')),
    dossier_level INTEGER NOT NULL CHECK (dossier_level IN (0, 1, 2)),
    schema_version TEXT NOT NULL CHECK (schema_version = 'identify-dossier-v1'),
    dossier_hash TEXT NOT NULL CHECK (length(dossier_hash) = 64 AND dossier_hash NOT GLOB '*[^0-9a-f]*' AND instr(dossier_hash, char(0)) = 0),
    source_manifest_hash TEXT NOT NULL CHECK (length(source_manifest_hash) = 64 AND source_manifest_hash NOT GLOB '*[^0-9a-f]*' AND instr(source_manifest_hash, char(0)) = 0),
    source_manifest_json TEXT NOT NULL,
    bytes_read_total INTEGER NOT NULL DEFAULT 0 CHECK (bytes_read_total >= 0 AND typeof(bytes_read_total) = 'integer'),
    created_at TEXT NOT NULL
);

CREATE TABLE ps_identify_dossier_payloads (
    dossier_id TEXT PRIMARY KEY NOT NULL REFERENCES ps_identify_dossiers(id) ON DELETE CASCADE,
    payload_json TEXT NOT NULL CHECK (length(CAST(payload_json AS BLOB)) <= 49152),
    server_envelope_json TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE TABLE ps_identify_suggestions (
    id TEXT PRIMARY KEY NOT NULL,
    dossier_id TEXT NOT NULL REFERENCES ps_identify_dossiers(id) ON DELETE RESTRICT,
    library_id TEXT,
    item_key TEXT NOT NULL CHECK (length(item_key) = 64 AND item_key NOT GLOB '*[^0-9a-f]*' AND instr(item_key, char(0)) = 0),
    logical_item_key TEXT NOT NULL,
    pending_import_id TEXT,
    dossier_hash TEXT NOT NULL CHECK (length(dossier_hash) = 64 AND dossier_hash NOT GLOB '*[^0-9a-f]*' AND instr(dossier_hash, char(0)) = 0),
    source_manifest_hash TEXT NOT NULL CHECK (length(source_manifest_hash) = 64 AND source_manifest_hash NOT GLOB '*[^0-9a-f]*' AND instr(source_manifest_hash, char(0)) = 0),
    version INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1),
    status TEXT NOT NULL CHECK (status IN ('suggested_high', 'suggested_review', 'suggested_extra', 'manual_required')),
    operator_decision TEXT NOT NULL CHECK (operator_decision IN ('pending', 'accepted', 'rejected', 'overridden', 'superseded')),
    agent_tier TEXT NOT NULL CHECK (agent_tier IN ('deterministic', 'cheap', 'strong_multimodal')),
    model_id TEXT,
    prompt_version TEXT,
    confidence_bp INTEGER NOT NULL CHECK (confidence_bp BETWEEN 0 AND 10000),
    proposed_kind TEXT CHECK (proposed_kind IN ('movie', 'series', 'anime_series', 'anime_movie', 'special')),
    proposed_tmdb_id INTEGER CHECK (proposed_tmdb_id IS NULL OR (proposed_tmdb_id >= 0 AND typeof(proposed_tmdb_id) = 'integer')),
    proposed_tvdb_id INTEGER CHECK (proposed_tvdb_id IS NULL OR (proposed_tvdb_id >= 0 AND typeof(proposed_tvdb_id) = 'integer')),
    proposed_anidb_id INTEGER CHECK (proposed_anidb_id IS NULL OR (proposed_anidb_id >= 0 AND typeof(proposed_anidb_id) = 'integer')),
    proposed_imdb_id TEXT,
    proposed_season INTEGER CHECK (proposed_season >= 0),
    episode_map_json TEXT NOT NULL DEFAULT '[]',
    citations_json TEXT NOT NULL DEFAULT '[]',
    verifier_status TEXT NOT NULL CHECK (verifier_status IN ('passed', 'passed_with_warnings', 'failed')),
    verifier_reason_code TEXT,
    verifier_failures_json TEXT NOT NULL DEFAULT '[]',
    verifier_warnings_json TEXT NOT NULL DEFAULT '[]',
    verifier_info_tags_json TEXT NOT NULL DEFAULT '[]',
    cost_usd_micros INTEGER NOT NULL DEFAULT 0 CHECK (cost_usd_micros >= 0 AND typeof(cost_usd_micros) = 'integer'),
    latency_ms INTEGER NOT NULL DEFAULT 0 CHECK (latency_ms >= 0 AND typeof(latency_ms) = 'integer'),
    idempotency_key TEXT,
    decided_by_user_id TEXT,
    decided_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE ps_identify_series_locks (
    tmdb_id INTEGER PRIMARY KEY NOT NULL CHECK (tmdb_id > 0),
    run_id TEXT NOT NULL,
    lease_expires_at TEXT NOT NULL
);

CREATE TABLE ps_identify_llm_cache (
    cache_key TEXT NOT NULL PRIMARY KEY CHECK (length(cache_key) = 64 AND cache_key NOT GLOB '*[^0-9a-f]*' AND instr(cache_key, char(0)) = 0),
    model_id TEXT NOT NULL,
    prompt_version TEXT NOT NULL,
    response_json TEXT NOT NULL,
    cost_usd_micros INTEGER NOT NULL DEFAULT 0 CHECK (cost_usd_micros >= 0 AND typeof(cost_usd_micros) = 'integer'),
    hits_count INTEGER NOT NULL DEFAULT 0 CHECK (hits_count >= 0 AND typeof(hits_count) = 'integer'),
    created_at TEXT NOT NULL,
    last_hit_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE TABLE ps_identify_working_blobs (
    blob_id TEXT PRIMARY KEY NOT NULL,
    producer TEXT NOT NULL CHECK (producer IN ('psc')),
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*' AND instr(sha256, char(0)) = 0),
    relative_working_path TEXT NOT NULL CHECK (relative_working_path = substr(sha256, 1, 2) || '/' || sha256 || '.jpg'),
    state TEXT NOT NULL CHECK (state IN ('active', 'purging', 'purged')),
    byte_size INTEGER NOT NULL CHECK (byte_size BETWEEN 1 AND 81920),
    width INTEGER NOT NULL CHECK (width BETWEEN 1 AND 640),
    height INTEGER NOT NULL CHECK (height BETWEEN 1 AND 640),
    created_at TEXT NOT NULL,
    purged_at TEXT,
    CHECK ((state = 'purged') = (purged_at IS NOT NULL))
);

CREATE TABLE ps_identify_artifact_refs (
    id TEXT PRIMARY KEY NOT NULL,
    blob_id TEXT NOT NULL REFERENCES ps_identify_working_blobs(blob_id) ON DELETE RESTRICT,
    dossier_id TEXT NOT NULL REFERENCES ps_identify_dossiers(id) ON DELETE RESTRICT,
    frame_id TEXT NOT NULL CHECK (frame_id IN ('f0', 'f1', 'f2')),
    position_pct INTEGER NOT NULL CHECK (position_pct BETWEEN 0 AND 100),
    expires_at TEXT NOT NULL,
    released_at TEXT,
    UNIQUE (dossier_id, frame_id)
);

CREATE INDEX ps_idx_identify_budget_parent
    ON ps_identify_budgets (parent_budget_id);

CREATE INDEX ps_idx_identify_budget_res_budget
    ON ps_identify_budget_reservations (budget_id);

CREATE INDEX ps_idx_identify_budget_res_open
    ON ps_identify_budget_reservations (budget_id, status, created_at, reservation_id) WHERE status IN ('reserved', 'uncertain_pending_reconcile');

CREATE INDEX ps_idx_identify_runs_budget
    ON ps_identify_runs (budget_id);

CREATE INDEX ps_idx_identify_runs_status
    ON ps_identify_runs (status, started_at DESC, id);

CREATE INDEX ps_idx_identify_dossiers_run
    ON ps_identify_dossiers (run_id);

CREATE INDEX ps_idx_identify_dossiers_hash
    ON ps_identify_dossiers (dossier_hash);

CREATE INDEX ps_idx_identify_dossiers_item
    ON ps_identify_dossiers (item_key, created_at DESC, id);

CREATE INDEX ps_idx_identify_payloads_expires
    ON ps_identify_dossier_payloads (expires_at, dossier_id);

CREATE INDEX ps_idx_identify_suggestions_dossier
    ON ps_identify_suggestions (dossier_id);

CREATE INDEX ps_idx_identify_suggestions_queue
    ON ps_identify_suggestions (operator_decision, status, confidence_bp DESC, id);

CREATE INDEX ps_idx_identify_suggestions_lib_queue
    ON ps_identify_suggestions (library_id, operator_decision, status, confidence_bp DESC, id);

CREATE INDEX ps_idx_identify_suggestions_pending_import
    ON ps_identify_suggestions (pending_import_id) WHERE pending_import_id IS NOT NULL;

CREATE INDEX ps_idx_identify_suggestions_s00_claim
    ON ps_identify_suggestions (library_id, proposed_tmdb_id, proposed_season) WHERE operator_decision IN ('pending', 'accepted') AND proposed_season = 0;

CREATE INDEX ps_idx_identify_suggestions_item
    ON ps_identify_suggestions (item_key, created_at DESC, id);

CREATE INDEX ps_idx_identify_suggestions_history
    ON ps_identify_suggestions (operator_decision, decided_at, id);

CREATE INDEX ps_idx_identify_series_locks_expires
    ON ps_identify_series_locks (lease_expires_at, tmdb_id);

CREATE INDEX ps_idx_identify_llm_cache_expires
    ON ps_identify_llm_cache (expires_at, cache_key);

CREATE INDEX ps_idx_identify_artifact_refs_blob
    ON ps_identify_artifact_refs (blob_id, released_at, expires_at);

CREATE INDEX ps_idx_identify_artifact_refs_exp
    ON ps_identify_artifact_refs (expires_at, id) WHERE released_at IS NULL;

CREATE UNIQUE INDEX ps_idx_identify_blobs_sha256
    ON ps_identify_working_blobs (producer, sha256) WHERE state <> 'purged';

CREATE INDEX ps_idx_identify_blobs_state
    ON ps_identify_working_blobs (state, blob_id) WHERE state IN ('active', 'purging');
