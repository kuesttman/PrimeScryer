ALTER TABLE ps_catalog_source_accounts ADD COLUMN previous_kind TEXT;
UPDATE ps_catalog_source_accounts SET previous_kind = kind;
ALTER TABLE ps_catalog_source_accounts DROP COLUMN kind;
ALTER TABLE ps_catalog_source_accounts ADD COLUMN kind TEXT NOT NULL DEFAULT 'm3u_url'
    CHECK (kind IN ('m3u_url', 'xtream', 'file'));
UPDATE ps_catalog_source_accounts SET kind = previous_kind;
ALTER TABLE ps_catalog_source_accounts DROP COLUMN previous_kind;

CREATE TABLE ps_catalog_source_files (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    account_id TEXT COLLATE "C" NOT NULL,
    active_account_id TEXT COLLATE "C" REFERENCES ps_catalog_source_accounts (id) ON DELETE SET NULL,
    size_bytes BIGINT NOT NULL DEFAULT 0,
    uploaded_at TIMESTAMPTZ NOT NULL,
    discard_at TIMESTAMPTZ NOT NULL,
    pending INTEGER NOT NULL CHECK (pending IN (0, 1)),
    retry_seconds BIGINT NOT NULL DEFAULT 0 CHECK (retry_seconds >= 0),
    CHECK (active_account_id IS NULL OR (active_account_id = account_id AND pending = 0))
);

CREATE UNIQUE INDEX ps_idx_catalog_source_files_active
    ON ps_catalog_source_files (active_account_id) WHERE active_account_id IS NOT NULL;

CREATE INDEX ps_idx_catalog_source_files_discard
    ON ps_catalog_source_files (discard_at, id) WHERE active_account_id IS NULL;
