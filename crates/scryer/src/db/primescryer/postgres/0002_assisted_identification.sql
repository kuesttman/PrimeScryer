CREATE TABLE ps_identify_budgets (
    budget_id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    parent_budget_id TEXT COLLATE "C" REFERENCES ps_identify_budgets(budget_id) DEFERRABLE INITIALLY DEFERRED,
    cap_usd_micros BIGINT NOT NULL CHECK (cap_usd_micros >= 0),
    spent_usd_micros BIGINT NOT NULL DEFAULT 0 CHECK (spent_usd_micros >= 0),
    reserved_usd_micros BIGINT NOT NULL DEFAULT 0 CHECK (reserved_usd_micros >= 0),
    uncertain_usd_micros BIGINT NOT NULL DEFAULT 0 CHECK (uncertain_usd_micros >= 0),
    overrun_usd_micros BIGINT NOT NULL DEFAULT 0 CHECK (overrun_usd_micros >= 0),
    updated_at TIMESTAMPTZ NOT NULL,
    CHECK (parent_budget_id <> budget_id)
);

CREATE TABLE ps_identify_runs (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('scan_assist', 'lab_dry_run', 'benchmark')),
    budget_id TEXT COLLATE "C" NOT NULL REFERENCES ps_identify_budgets(budget_id) ON DELETE RESTRICT,
    library_id TEXT COLLATE "C",
    facet TEXT NOT NULL CHECK (facet IN ('movie', 'series', 'anime')),
    scope_root_hash TEXT COLLATE "C" NOT NULL CHECK (scope_root_hash ~ '^[0-9a-f]{64}$'),
    status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'budget_stopped', 'failed', 'cancelled')),
    items_total BIGINT NOT NULL DEFAULT 0 CHECK (items_total >= 0),
    items_deterministic BIGINT NOT NULL DEFAULT 0 CHECK (items_deterministic >= 0),
    items_suggested_high BIGINT NOT NULL DEFAULT 0 CHECK (items_suggested_high >= 0),
    items_suggested_review BIGINT NOT NULL DEFAULT 0 CHECK (items_suggested_review >= 0),
    items_manual BIGINT NOT NULL DEFAULT 0 CHECK (items_manual >= 0),
    failure_reason TEXT,
    started_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ,
    CHECK ((library_id IS NOT NULL) = (mode = 'scan_assist'))
);

CREATE TABLE ps_identify_budget_reservations (
    reservation_id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    budget_id TEXT COLLATE "C" NOT NULL REFERENCES ps_identify_budgets(budget_id) ON DELETE RESTRICT,
    run_id TEXT COLLATE "C" NOT NULL,
    dossier_hash TEXT COLLATE "C" NOT NULL CHECK (dossier_hash ~ '^[0-9a-f]{64}$'),
    model_id TEXT NOT NULL,
    attempt_kind TEXT NOT NULL CHECK (attempt_kind IN ('primary', 'retry', 'repair')),
    max_cost_usd_micros BIGINT NOT NULL CHECK (max_cost_usd_micros >= 0),
    actual_cost_usd_micros BIGINT CHECK (actual_cost_usd_micros >= 0),
    status TEXT NOT NULL CHECK (status IN ('reserved', 'settled', 'released', 'uncertain_pending_reconcile')),
    provider_request_id TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    settled_at TIMESTAMPTZ
);

CREATE TABLE ps_identify_dossiers (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    run_id TEXT COLLATE "C" NOT NULL REFERENCES ps_identify_runs(id) ON DELETE RESTRICT,
    library_id TEXT COLLATE "C",
    scan_session_id TEXT COLLATE "C",
    item_key TEXT COLLATE "C" NOT NULL CHECK (item_key ~ '^[0-9a-f]{64}$'),
    logical_item_key TEXT COLLATE "C" NOT NULL,
    pending_import_id TEXT COLLATE "C",
    scope TEXT NOT NULL CHECK (scope IN ('file', 'folder')),
    facet_hint TEXT NOT NULL CHECK (facet_hint IN ('movie', 'series', 'anime', 'unknown')),
    dossier_level INTEGER NOT NULL CHECK (dossier_level IN (0, 1, 2)),
    schema_version TEXT NOT NULL CHECK (schema_version = 'identify-dossier-v1'),
    dossier_hash TEXT COLLATE "C" NOT NULL CHECK (dossier_hash ~ '^[0-9a-f]{64}$'),
    source_manifest_hash TEXT COLLATE "C" NOT NULL CHECK (source_manifest_hash ~ '^[0-9a-f]{64}$'),
    source_manifest_json TEXT NOT NULL,
    bytes_read_total BIGINT NOT NULL DEFAULT 0 CHECK (bytes_read_total >= 0),
    created_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE ps_identify_dossier_payloads (
    dossier_id TEXT COLLATE "C" PRIMARY KEY NOT NULL REFERENCES ps_identify_dossiers(id) ON DELETE CASCADE,
    payload_json TEXT NOT NULL CHECK (octet_length(payload_json) <= 49152),
    server_envelope_json TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE ps_identify_suggestions (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    dossier_id TEXT COLLATE "C" NOT NULL REFERENCES ps_identify_dossiers(id) ON DELETE RESTRICT,
    library_id TEXT COLLATE "C",
    item_key TEXT COLLATE "C" NOT NULL CHECK (item_key ~ '^[0-9a-f]{64}$'),
    logical_item_key TEXT COLLATE "C" NOT NULL,
    pending_import_id TEXT COLLATE "C",
    dossier_hash TEXT COLLATE "C" NOT NULL CHECK (dossier_hash ~ '^[0-9a-f]{64}$'),
    source_manifest_hash TEXT COLLATE "C" NOT NULL CHECK (source_manifest_hash ~ '^[0-9a-f]{64}$'),
    version INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1),
    status TEXT NOT NULL CHECK (status IN ('suggested_high', 'suggested_review', 'suggested_extra', 'manual_required')),
    operator_decision TEXT NOT NULL CHECK (operator_decision IN ('pending', 'accepted', 'rejected', 'overridden', 'superseded')),
    agent_tier TEXT NOT NULL CHECK (agent_tier IN ('deterministic', 'cheap', 'strong_multimodal')),
    model_id TEXT,
    prompt_version TEXT,
    confidence_bp INTEGER NOT NULL CHECK (confidence_bp BETWEEN 0 AND 10000),
    proposed_kind TEXT CHECK (proposed_kind IN ('movie', 'series', 'anime_series', 'anime_movie', 'special')),
    proposed_tmdb_id BIGINT CHECK (proposed_tmdb_id >= 0),
    proposed_tvdb_id BIGINT CHECK (proposed_tvdb_id >= 0),
    proposed_anidb_id BIGINT CHECK (proposed_anidb_id >= 0),
    proposed_imdb_id TEXT,
    proposed_season INTEGER CHECK (proposed_season >= 0),
    episode_map_json TEXT NOT NULL DEFAULT '[]',
    citations_json TEXT NOT NULL DEFAULT '[]',
    verifier_status TEXT NOT NULL CHECK (verifier_status IN ('passed', 'passed_with_warnings', 'failed')),
    verifier_reason_code TEXT,
    verifier_failures_json TEXT NOT NULL DEFAULT '[]',
    verifier_warnings_json TEXT NOT NULL DEFAULT '[]',
    verifier_info_tags_json TEXT NOT NULL DEFAULT '[]',
    cost_usd_micros BIGINT NOT NULL DEFAULT 0 CHECK (cost_usd_micros >= 0),
    latency_ms BIGINT NOT NULL DEFAULT 0 CHECK (latency_ms >= 0),
    idempotency_key TEXT COLLATE "C",
    decided_by_user_id TEXT COLLATE "C",
    decided_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE ps_identify_series_locks (
    tmdb_id BIGINT PRIMARY KEY NOT NULL CHECK (tmdb_id > 0),
    run_id TEXT COLLATE "C" NOT NULL,
    lease_expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE ps_identify_llm_cache (
    cache_key TEXT COLLATE "C" NOT NULL PRIMARY KEY CHECK (cache_key ~ '^[0-9a-f]{64}$'),
    model_id TEXT NOT NULL,
    prompt_version TEXT NOT NULL,
    response_json TEXT NOT NULL,
    cost_usd_micros BIGINT NOT NULL DEFAULT 0 CHECK (cost_usd_micros >= 0),
    hits_count BIGINT NOT NULL DEFAULT 0 CHECK (hits_count >= 0),
    created_at TIMESTAMPTZ NOT NULL,
    last_hit_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE ps_identify_working_blobs (
    blob_id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    producer TEXT NOT NULL CHECK (producer IN ('psc')),
    sha256 TEXT COLLATE "C" NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    relative_working_path TEXT NOT NULL CHECK (relative_working_path = substr(sha256, 1, 2) || '/' || sha256 || '.jpg'),
    state TEXT NOT NULL CHECK (state IN ('active', 'purging', 'purged')),
    byte_size INTEGER NOT NULL CHECK (byte_size BETWEEN 1 AND 81920),
    width INTEGER NOT NULL CHECK (width BETWEEN 1 AND 640),
    height INTEGER NOT NULL CHECK (height BETWEEN 1 AND 640),
    created_at TIMESTAMPTZ NOT NULL,
    purged_at TIMESTAMPTZ,
    CHECK ((state = 'purged') = (purged_at IS NOT NULL))
);

CREATE TABLE ps_identify_artifact_refs (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    blob_id TEXT COLLATE "C" NOT NULL REFERENCES ps_identify_working_blobs(blob_id) ON DELETE RESTRICT,
    dossier_id TEXT COLLATE "C" NOT NULL REFERENCES ps_identify_dossiers(id) ON DELETE RESTRICT,
    frame_id TEXT NOT NULL CHECK (frame_id IN ('f0', 'f1', 'f2')),
    position_pct INTEGER NOT NULL CHECK (position_pct BETWEEN 0 AND 100),
    expires_at TIMESTAMPTZ NOT NULL,
    released_at TIMESTAMPTZ,
    UNIQUE (dossier_id, frame_id)
);

CREATE INDEX ps_idx_identify_budget_parent
    ON ps_identify_budgets (parent_budget_id);

CREATE INDEX ps_idx_identify_budget_res_budget
    ON ps_identify_budget_reservations (budget_id);

CREATE INDEX ps_idx_identify_budget_res_open
    ON ps_identify_budget_reservations (budget_id, status, created_at, reservation_id COLLATE "C") WHERE status IN ('reserved', 'uncertain_pending_reconcile');

CREATE INDEX ps_idx_identify_runs_budget
    ON ps_identify_runs (budget_id);

CREATE INDEX ps_idx_identify_runs_status
    ON ps_identify_runs (status, started_at DESC, id COLLATE "C");

CREATE INDEX ps_idx_identify_dossiers_run
    ON ps_identify_dossiers (run_id);

CREATE INDEX ps_idx_identify_dossiers_hash
    ON ps_identify_dossiers (dossier_hash);

CREATE INDEX ps_idx_identify_dossiers_item
    ON ps_identify_dossiers (item_key, created_at DESC, id COLLATE "C");

CREATE INDEX ps_idx_identify_payloads_expires
    ON ps_identify_dossier_payloads (expires_at, dossier_id COLLATE "C");

CREATE INDEX ps_idx_identify_suggestions_dossier
    ON ps_identify_suggestions (dossier_id);

CREATE INDEX ps_idx_identify_suggestions_queue
    ON ps_identify_suggestions (operator_decision, status, confidence_bp DESC, id COLLATE "C")
    INCLUDE (dossier_id, library_id, verifier_reason_code);

CREATE INDEX ps_idx_identify_suggestions_lib_queue
    ON ps_identify_suggestions (library_id, operator_decision, status, confidence_bp DESC, id COLLATE "C")
    INCLUDE (dossier_id, verifier_reason_code);

CREATE INDEX ps_idx_identify_suggestions_pending_import
    ON ps_identify_suggestions (pending_import_id) WHERE pending_import_id IS NOT NULL;

CREATE INDEX ps_idx_identify_suggestions_s00_claim
    ON ps_identify_suggestions (library_id, proposed_tmdb_id, proposed_season) WHERE operator_decision IN ('pending', 'accepted') AND proposed_season = 0;

CREATE INDEX ps_idx_identify_suggestions_item
    ON ps_identify_suggestions (item_key, created_at DESC, id COLLATE "C");

CREATE INDEX ps_idx_identify_suggestions_history
    ON ps_identify_suggestions (operator_decision, decided_at, id COLLATE "C");

CREATE INDEX ps_idx_identify_series_locks_expires
    ON ps_identify_series_locks (lease_expires_at, tmdb_id);

CREATE INDEX ps_idx_identify_llm_cache_expires
    ON ps_identify_llm_cache (expires_at, cache_key COLLATE "C");

CREATE INDEX ps_idx_identify_artifact_refs_blob
    ON ps_identify_artifact_refs (blob_id, released_at, expires_at);

CREATE INDEX ps_idx_identify_artifact_refs_exp
    ON ps_identify_artifact_refs (expires_at, id COLLATE "C") WHERE released_at IS NULL;

CREATE UNIQUE INDEX ps_idx_identify_blobs_sha256
    ON ps_identify_working_blobs (producer, sha256) WHERE state <> 'purged';

CREATE INDEX ps_idx_identify_blobs_state
    ON ps_identify_working_blobs (state, blob_id COLLATE "C") WHERE state IN ('active', 'purging');
