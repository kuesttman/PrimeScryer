-- Keep the journal for the lifetime of the approval and any future undo.
CREATE TABLE ps_intake_exec_runs (
    id TEXT NOT NULL PRIMARY KEY,
    owner_id TEXT NOT NULL,
    batch_id TEXT NOT NULL,
    review_id TEXT,
    parent_run_id TEXT REFERENCES ps_intake_exec_runs (id) DEFERRABLE INITIALLY DEFERRED,
    request_id TEXT NOT NULL,
    request_body TEXT NOT NULL,
    library_ids TEXT NOT NULL,
    binding TEXT NOT NULL,
    state TEXT NOT NULL,
    version BIGINT NOT NULL DEFAULT 1,
    cursor BIGINT NOT NULL DEFAULT 0,
    attempts BIGINT NOT NULL DEFAULT 0,
    effect_count BIGINT NOT NULL DEFAULT 0,
    reason_code TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    next_run_at TIMESTAMPTZ,
    closed_at TIMESTAMPTZ,
    UNIQUE (owner_id, request_id),
    UNIQUE (review_id)
);

CREATE INDEX ps_intake_exec_runs_owner
    ON ps_intake_exec_runs (owner_id, created_at DESC, id DESC);
CREATE INDEX ps_intake_exec_runs_work
    ON ps_intake_exec_runs (state, next_run_at, id);
CREATE INDEX ps_intake_exec_runs_retention
    ON ps_intake_exec_runs (closed_at, id);
CREATE INDEX ps_intake_exec_runs_inverse
    ON ps_intake_exec_runs (parent_run_id, state, id);
CREATE INDEX ps_intake_exec_runs_batch
    ON ps_intake_exec_runs (batch_id, state, id);

CREATE TABLE ps_intake_exec_effects (
    run_id TEXT NOT NULL REFERENCES ps_intake_exec_runs (id),
    sequence BIGINT NOT NULL,
    group_id TEXT NOT NULL,
    drive_id TEXT NOT NULL,
    drive_file_id TEXT NOT NULL,
    original_sequence BIGINT,
    state TEXT NOT NULL,
    intent TEXT NOT NULL,
    proof TEXT,
    reason_code TEXT,
    PRIMARY KEY (run_id, sequence)
);
CREATE INDEX ps_intake_exec_effects_work
    ON ps_intake_exec_effects (run_id, state, sequence);
CREATE INDEX ps_intake_exec_effects_group
    ON ps_intake_exec_effects (run_id, group_id, sequence);
CREATE INDEX ps_intake_exec_effects_file
    ON ps_intake_exec_effects (drive_id, drive_file_id, run_id, sequence);
CREATE UNIQUE INDEX ps_intake_exec_effects_inverse
    ON ps_intake_exec_effects (run_id, original_sequence);

CREATE TABLE ps_intake_exec_claims (
    kind TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    resource_key TEXT NOT NULL,
    run_id TEXT NOT NULL,
    sequence BIGINT NOT NULL,
    PRIMARY KEY (kind, scope_key, resource_key),
    FOREIGN KEY (run_id, sequence) REFERENCES ps_intake_exec_effects (run_id, sequence)
);
CREATE INDEX ps_intake_exec_claims_effect
    ON ps_intake_exec_claims (run_id, sequence);

-- Copy pages follow the immutable review sequence, including across sparse selections.
CREATE INDEX ps_intake_exec_items_archive_page
    ON ps_intake_exec_items (review_id, sequence)
    WHERE action = 'ARCHIVE_IDENTICAL' AND reason_code IS NULL;
