-- Local approval binds to a credential revision and is cleared on restore.
CREATE TABLE ps_drive_write_access (
    account_id TEXT PRIMARY KEY NOT NULL REFERENCES ps_drive_accounts(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    credential_revision INTEGER CHECK (credential_revision >= 1),
    enabled_by TEXT,
    enabled_at TEXT,
    CHECK (
        (credential_revision IS NULL AND enabled_by IS NULL AND enabled_at IS NULL)
        OR (credential_revision IS NOT NULL AND enabled_by IS NOT NULL AND enabled_at IS NOT NULL)
    )
);
