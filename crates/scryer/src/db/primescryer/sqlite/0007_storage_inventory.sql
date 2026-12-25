-- Storage connections, the inventory of the remote folder behind a library
-- root, and what comparing that inventory with the catalog leaves behind.
-- No foreign key leaves ps_*: library_root_id, media_file_id and the user ids
-- name upstream rows and are checked by the application.

-- At most ten rows, a limit the application enforces. Never pruned.
CREATE TABLE ps_storage_connections (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 120 AND instr(name, char(0)) = 0),
    provider TEXT NOT NULL,                              -- 'google_drive'
    auth_kind TEXT NOT NULL,                             -- 'oauth_user' | 'service_account'
    access_scope TEXT NOT NULL,                          -- 'metadata_read'
    credential_encrypted TEXT,                           -- encrypted envelope, never plain text
    credential_revision INTEGER NOT NULL DEFAULT 0 CHECK (credential_revision >= 0),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    status TEXT NOT NULL DEFAULT 'pending',              -- 'pending' | 'ready' | 'attention'
    status_reason TEXT,                                  -- a STORAGE_* code, never a sentence
    last_verified_at TEXT,
    created_by_user_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX ps_idx_storage_connections_name ON ps_storage_connections (name);

-- One row per library root kept on remote storage. Never pruned.
CREATE TABLE ps_storage_root_bindings (
    id TEXT PRIMARY KEY NOT NULL,
    connection_id TEXT NOT NULL REFERENCES ps_storage_connections (id),
    library_root_id TEXT NOT NULL,
    remote_drive_id TEXT,                                -- NULL outside a shared drive
    remote_folder_id TEXT NOT NULL CHECK (length(remote_folder_id) BETWEEN 1 AND 256),
    name_encoding TEXT NOT NULL DEFAULT 'identity',      -- how the mount spells remote names
    last_generation INTEGER NOT NULL DEFAULT 0 CHECK (last_generation >= 0),
    created_by_user_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX ps_idx_storage_bindings_root ON ps_storage_root_bindings (library_root_id);
CREATE INDEX ps_idx_storage_bindings_connection ON ps_storage_root_bindings (connection_id, id);

-- One row per inventory pass. The application keeps the thirty newest closed
-- runs of a binding and removes an older one only after its objects are purged.
CREATE TABLE ps_storage_inventory_runs (
    id TEXT PRIMARY KEY NOT NULL,
    binding_id TEXT NOT NULL REFERENCES ps_storage_root_bindings (id),
    generation INTEGER NOT NULL CHECK (generation >= 1),
    trigger_source TEXT NOT NULL,                        -- 'manual' | 'schedule'
    status TEXT NOT NULL,                                -- 'building' | 'active' | 'superseded' | 'failed' | 'canceled'
    failure_reason TEXT,                                 -- a STORAGE_* code, never a sentence
    folders_listed INTEGER NOT NULL DEFAULT 0 CHECK (folders_listed >= 0),
    objects_seen INTEGER NOT NULL DEFAULT 0 CHECK (objects_seen >= 0),
    quota_units INTEGER NOT NULL DEFAULT 0 CHECK (quota_units >= 0),
    objects_purged_at TEXT, started_at TEXT NOT NULL, completed_at TEXT,
    activated_at TEXT, superseded_at TEXT,
    UNIQUE (binding_id, generation),
    CHECK (failure_reason IS NULL OR status IN ('failed', 'canceled'))
);
CREATE UNIQUE INDEX ps_idx_storage_runs_one_active
    ON ps_storage_inventory_runs (binding_id) WHERE status = 'active';
CREATE UNIQUE INDEX ps_idx_storage_runs_one_building
    ON ps_storage_inventory_runs (binding_id) WHERE status = 'building';
CREATE INDEX ps_idx_storage_runs_to_purge ON ps_storage_inventory_runs (binding_id, generation)
    WHERE objects_purged_at IS NULL AND status IN ('superseded', 'failed', 'canceled');

-- Grows with the library: one row per remote object and generation. The
-- generation being built and the active one coexist, so a pass that fails
-- leaves the active inventory whole. The rows of a superseded, failed or
-- canceled generation are deleted in batches after the switch, never before.
CREATE TABLE ps_storage_objects (
    binding_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    remote_id TEXT NOT NULL CHECK (length(remote_id) BETWEEN 1 AND 256),
    parent_remote_id TEXT,
    name TEXT NOT NULL CHECK (length(name) >= 1 AND instr(name, char(0)) = 0),
    relative_path TEXT NOT NULL CHECK (length(relative_path) >= 1 AND instr(relative_path, char(0)) = 0),
    path_key TEXT NOT NULL CHECK (length(path_key) = 64),
    kind TEXT NOT NULL,                                  -- 'folder' | 'video' | 'shortcut' | 'other'
    mime_type TEXT,
    size_bytes INTEGER CHECK (size_bytes >= 0),
    md5 TEXT CHECK (length(md5) = 32),
    sha256 TEXT CHECK (length(sha256) = 64),
    head_revision_id TEXT,
    remote_version INTEGER CHECK (remote_version >= 0),
    remote_modified_at TEXT,
    shortcut_target_id TEXT,
    children_listed INTEGER NOT NULL DEFAULT 0 CHECK (children_listed IN (0, 1)),
    PRIMARY KEY (binding_id, generation, remote_id),
    FOREIGN KEY (binding_id, generation) REFERENCES ps_storage_inventory_runs (binding_id, generation)
);
CREATE INDEX ps_idx_storage_objects_path
    ON ps_storage_objects (binding_id, generation, path_key, remote_id);
CREATE INDEX ps_idx_storage_objects_sha256
    ON ps_storage_objects (sha256, binding_id, generation, remote_id) WHERE sha256 IS NOT NULL;
CREATE INDEX ps_idx_storage_objects_md5
    ON ps_storage_objects (md5, size_bytes, binding_id, generation, remote_id) WHERE md5 IS NOT NULL;
-- The folders a pass still has to list, so a resumed pass reads none twice.
CREATE INDEX ps_idx_storage_objects_frontier
    ON ps_storage_objects (binding_id, generation, remote_id)
    WHERE kind = 'folder' AND children_listed = 0;

-- One row per catalog file tied to exactly one remote object. Follows the
-- catalog: the comparison pass removes, in batches, a row whose file is gone.
CREATE TABLE ps_storage_file_links (
    media_file_id TEXT PRIMARY KEY NOT NULL,
    binding_id TEXT NOT NULL REFERENCES ps_storage_root_bindings (id),
    remote_id TEXT NOT NULL CHECK (length(remote_id) BETWEEN 1 AND 256),
    head_revision_id TEXT,
    remote_version INTEGER CHECK (remote_version >= 0),
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    md5 TEXT CHECK (length(md5) = 32),
    sha256 TEXT CHECK (length(sha256) = 64),
    generation INTEGER NOT NULL CHECK (generation >= 1),
    verified_at TEXT NOT NULL
);
CREATE UNIQUE INDEX ps_idx_storage_links_remote ON ps_storage_file_links (binding_id, remote_id);
CREATE INDEX ps_idx_storage_links_verified
    ON ps_storage_file_links (binding_id, verified_at, media_file_id);
CREATE INDEX ps_idx_storage_links_sha256
    ON ps_storage_file_links (sha256, media_file_id) WHERE sha256 IS NOT NULL;
CREATE INDEX ps_idx_storage_links_md5
    ON ps_storage_file_links (md5, size_bytes, media_file_id) WHERE md5 IS NOT NULL;

-- Grows with what the comparison cannot settle alone. An open case is never
-- pruned. A resolved one follows history retention.
CREATE TABLE ps_storage_discrepancies (
    id TEXT PRIMARY KEY NOT NULL,
    binding_id TEXT NOT NULL REFERENCES ps_storage_root_bindings (id),
    kind TEXT NOT NULL,                                  -- 'remote_only' | 'local_only' | 'path_ambiguous' | 'size_mismatch' | 'shortcut'
    subject_key TEXT NOT NULL CHECK (length(subject_key) = 64),
    remote_id TEXT, media_file_id TEXT,
    path_key TEXT CHECK (length(path_key) = 64),
    detail_json TEXT NOT NULL DEFAULT '{}' CHECK (length(CAST(detail_json AS BLOB)) <= 2048),
    generation INTEGER NOT NULL CHECK (generation >= 1),
    decision TEXT,                                       -- 'explained' | 'ignored' | 'to_fix'
    decided_by_user_id TEXT, decided_at TEXT,
    resolved_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    CHECK ((decision IS NULL) = (decided_at IS NULL))
);
CREATE UNIQUE INDEX ps_idx_storage_discrepancies_subject
    ON ps_storage_discrepancies (binding_id, kind, subject_key);
CREATE INDEX ps_idx_storage_discrepancies_pending
    ON ps_storage_discrepancies (binding_id, kind, id)
    WHERE resolved_at IS NULL AND decision IS NULL;
CREATE INDEX ps_idx_storage_discrepancies_decided
    ON ps_storage_discrepancies (binding_id, kind, id)
    WHERE resolved_at IS NULL AND decision IS NOT NULL;
CREATE INDEX ps_idx_storage_discrepancies_resolved
    ON ps_storage_discrepancies (resolved_at, id) WHERE resolved_at IS NOT NULL;
