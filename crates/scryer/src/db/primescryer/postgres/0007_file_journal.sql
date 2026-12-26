CREATE TABLE ps_file_batches (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    kind TEXT COLLATE "C" NOT NULL,
    title_id TEXT COLLATE "C" NOT NULL,
    actor_user_id TEXT COLLATE "C",
    destination_folder TEXT COLLATE "C",
    closed_at TEXT COLLATE "C",
    had_moves INTEGER NOT NULL DEFAULT 0 CHECK (had_moves IN (0, 1)),
    undo_of TEXT COLLATE "C",
    created_at TEXT COLLATE "C" NOT NULL
);

CREATE TABLE ps_file_operations (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    batch_id TEXT COLLATE "C" NOT NULL REFERENCES ps_file_batches (id),
    sequence BIGINT NOT NULL,
    stage BIGINT NOT NULL,
    kind TEXT COLLATE "C" NOT NULL,
    medium TEXT COLLATE "C" NOT NULL,
    title_id TEXT COLLATE "C" NOT NULL,
    file_id TEXT COLLATE "C",
    collection_id TEXT COLLATE "C",
    primary_operation_id TEXT COLLATE "C",
    source_path TEXT COLLATE "C" NOT NULL,
    destination_path TEXT COLLATE "C" NOT NULL,
    intermediate_path TEXT COLLATE "C",
    size_bytes BIGINT CHECK (size_bytes >= 0),
    proof TEXT COLLATE "C",
    state TEXT COLLATE "C" NOT NULL CHECK (state IN ('open', 'done', 'failed', 'undone')),
    reason_code TEXT COLLATE "C",
    undone_by TEXT COLLATE "C",
    created_at TEXT COLLATE "C" NOT NULL,
    closed_at TEXT COLLATE "C",
    CHECK ((state = 'open') = (closed_at IS NULL)),
    UNIQUE (batch_id, sequence)
);

CREATE INDEX ps_idx_file_batches_closed ON ps_file_batches (closed_at, id)
    WHERE closed_at IS NOT NULL;
CREATE INDEX ps_idx_file_batches_open_id ON ps_file_batches (id)
    WHERE closed_at IS NULL;
CREATE UNIQUE INDEX ps_idx_file_batches_open_title ON ps_file_batches (title_id)
    WHERE closed_at IS NULL;
CREATE INDEX ps_idx_file_ops_date ON ps_file_operations (created_at, id);
CREATE INDEX ps_idx_file_ops_title ON ps_file_operations (title_id, created_at, id);
CREATE INDEX ps_idx_file_ops_kind ON ps_file_operations (kind, created_at, id);
CREATE INDEX ps_idx_file_ops_state ON ps_file_operations (state, created_at, id);
CREATE INDEX ps_idx_file_ops_batch_date ON ps_file_operations (batch_id, created_at, id);
CREATE INDEX ps_idx_file_ops_recover ON ps_file_operations (batch_id, stage, sequence)
    WHERE closed_at IS NULL;
CREATE UNIQUE INDEX ps_idx_file_ops_open_source ON ps_file_operations (source_path)
    WHERE closed_at IS NULL;
CREATE UNIQUE INDEX ps_idx_file_ops_open_destination ON ps_file_operations (destination_path)
    WHERE closed_at IS NULL;
CREATE UNIQUE INDEX ps_idx_file_ops_open_intermediate ON ps_file_operations (intermediate_path)
    WHERE closed_at IS NULL AND intermediate_path IS NOT NULL;
CREATE UNIQUE INDEX ps_idx_file_ops_open_file ON ps_file_operations (file_id)
    WHERE closed_at IS NULL AND file_id IS NOT NULL;
CREATE INDEX ps_idx_file_ops_closed ON ps_file_operations (closed_at, id)
    WHERE closed_at IS NOT NULL;
