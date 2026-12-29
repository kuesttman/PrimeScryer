CREATE TABLE ps_intake_profiles (
    id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    source TEXT NOT NULL,
    rules TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX ps_intake_profiles_owner_updated ON ps_intake_profiles (owner_id, updated_at DESC, id DESC);

CREATE TABLE ps_intake_batches (
    id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    snapshot TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('SCANNING', 'PAUSED', 'READY', 'FAILED', 'CANCELLED')),
    revision BIGINT NOT NULL,
    summary TEXT NOT NULL,
    observed BIGINT NOT NULL,
    reason TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    UNIQUE (owner_id, request_id)
);
CREATE UNIQUE INDEX ps_intake_batches_one_scan ON ps_intake_batches (state) WHERE state = 'SCANNING';
CREATE INDEX ps_intake_batches_owner_created ON ps_intake_batches (owner_id, created_at DESC, id DESC, expires_at);
CREATE INDEX ps_intake_batches_expiry ON ps_intake_batches (expires_at, id);

CREATE TABLE ps_intake_folders (
    batch_id TEXT NOT NULL REFERENCES ps_intake_batches (id) ON DELETE CASCADE,
    folder_id TEXT NOT NULL,
    path TEXT NOT NULL,
    token TEXT,
    restarts BIGINT NOT NULL DEFAULT 0 CHECK (restarts BETWEEN 0 AND 2),
    sequence BIGINT NOT NULL,
    PRIMARY KEY (batch_id, folder_id)
);
CREATE UNIQUE INDEX ps_intake_folders_sequence ON ps_intake_folders (batch_id, sequence);

CREATE TABLE ps_intake_items (
    batch_id TEXT NOT NULL REFERENCES ps_intake_batches (id) ON DELETE CASCADE,
    drive_file_id TEXT NOT NULL,
    sequence BIGINT NOT NULL,
    decision TEXT CHECK (decision IN ('INCLUDED', 'EXCLUDED', 'UNUSABLE')),
    rule_index BIGINT,
    path TEXT,
    target TEXT,
    size_bytes BIGINT,
    name_json TEXT,
    parent_path TEXT,
    reason TEXT,
    PRIMARY KEY (batch_id, drive_file_id)
);
CREATE UNIQUE INDEX ps_intake_items_sequence ON ps_intake_items (batch_id, sequence);
CREATE INDEX ps_intake_items_decision ON ps_intake_items (batch_id, decision, sequence);
CREATE INDEX ps_intake_items_visible ON ps_intake_items (batch_id, sequence) WHERE decision IS NOT NULL;
