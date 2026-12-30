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
    root_library_id TEXT NOT NULL,
    root_path TEXT NOT NULL,
    account_id TEXT NOT NULL,
    credential_revision BIGINT NOT NULL,
    scope_id TEXT NOT NULL,
    proof_id TEXT NOT NULL,
    folder_id TEXT,
    folder_proof TEXT,
    matched_sample_count BIGINT CHECK (matched_sample_count >= 0),
    sparse_file_count BIGINT CHECK (sparse_file_count IN (0, 1)),
    outside_file_path TEXT,
    outside_file_size BIGINT CHECK (outside_file_size > 0),
    verified BIGINT NOT NULL CHECK (verified IN (0, 1)),
    CHECK ((folder_id IS NULL AND folder_proof IS NULL)
        OR (folder_id IS NOT NULL AND folder_proof IS NOT NULL)),
    CHECK ((outside_file_path IS NOT NULL) = (outside_file_size IS NOT NULL)),
    CHECK ((outside_file_path IS NOT NULL)
        = (folder_id IS NULL AND COALESCE(sparse_file_count, -1) = 1)),
    PRIMARY KEY (drive_id, root_id)
);

CREATE INDEX ps_intake_profiles_drive_id ON ps_intake_profiles ((CAST(source AS JSONB) ->> 'drive_id'), id);

-- Keep inverse links with the original proof. History retention may prune
-- the inverse run first, so the audit ID deliberately has no foreign key.
-- Freeze undo before retention can remove the first page of a journal.
ALTER TABLE ps_intake_exec_runs ADD COLUMN undo_expired BIGINT NOT NULL DEFAULT 0
    CHECK (undo_expired IN (0, 1));

ALTER TABLE ps_intake_exec_effects ADD COLUMN undone_by_run_id TEXT;

CREATE INDEX ps_intake_exec_undo_work ON ps_intake_exec_runs (next_run_at, id)
    WHERE state = 'COPYING' AND parent_run_id IS NOT NULL;
CREATE INDEX ps_intake_exec_undo_page ON ps_intake_exec_effects (run_id, sequence DESC)
    WHERE original_sequence IS NULL AND substr(drive_file_id, 1, 8) <> ':folder:'
      AND state IN ('DRIVE_CONFIRMED', 'ARMED', 'SENT_UNPROVED', 'DIVERGED');
CREATE INDEX ps_intake_exec_undo_group_page ON ps_intake_exec_effects (run_id, group_id, sequence DESC)
    WHERE original_sequence IS NULL AND substr(drive_file_id, 1, 8) <> ':folder:'
      AND state IN ('DRIVE_CONFIRMED', 'ARMED', 'SENT_UNPROVED', 'DIVERGED');
CREATE INDEX ps_intake_exec_undo_group_uncertain ON ps_intake_exec_effects (run_id, group_id)
    WHERE state IN ('ARMED', 'SENT_UNPROVED', 'DIVERGED');

-- Count selected archival files by group without revisiting other groups.
CREATE INDEX ps_intake_exec_items_archive_selection
    ON ps_intake_exec_items (review_id, group_id)
    WHERE action = 'ARCHIVE_IDENTICAL' AND reason_code IS NULL;
