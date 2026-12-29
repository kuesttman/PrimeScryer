ALTER TABLE ps_drive_roots ADD COLUMN discard_path TEXT NOT NULL DEFAULT 'Downloads/Descartados';
ALTER TABLE ps_drive_roots ADD COLUMN discard_path_version BIGINT NOT NULL DEFAULT 1 CHECK (discard_path_version >= 1);
ALTER TABLE ps_drive_roots ADD COLUMN archive_scope_id TEXT NOT NULL DEFAULT '';

-- Root IDs belong to the upstream catalog. Orphaned bindings are pruned by
-- intake maintenance. Drive roots belong to this migration track.
CREATE TABLE ps_intake_library_drive_bindings (
    drive_id TEXT NOT NULL REFERENCES ps_drive_roots (drive_id) ON DELETE CASCADE,
    root_id TEXT NOT NULL,
    version BIGINT NOT NULL DEFAULT 1 CHECK (version >= 1),
    root_revision TEXT NOT NULL,
    account_id TEXT NOT NULL,
    credential_revision BIGINT NOT NULL,
    scope_id TEXT NOT NULL,
    proof_id TEXT NOT NULL,
    folder_id TEXT,
    folder_proof TEXT,
    verified BIGINT NOT NULL CHECK (verified IN (0, 1)),
    CHECK ((folder_id IS NULL AND folder_proof IS NULL)
        OR (folder_id IS NOT NULL AND folder_proof IS NOT NULL)),
    PRIMARY KEY (drive_id, root_id)
);

CREATE INDEX ps_intake_profiles_drive_id ON ps_intake_profiles ((CAST(source AS JSONB) ->> 'drive_id'), id);
