-- Google accounts connected from the settings screen. `kind` leaves room for
-- the OAuth user connection. `secret_encrypted` is sealed with the instance
-- key; nothing else of the uploaded file is kept. `credential_revision` grows
-- with each replaced key, and `sort_order` is the order accounts were added in.
CREATE TABLE ps_drive_accounts (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    kind TEXT COLLATE "C" NOT NULL CHECK (kind IN ('service_account', 'oauth_user')),
    email TEXT COLLATE "C" NOT NULL,
    project_id TEXT,
    key_id TEXT COLLATE "C" NOT NULL,
    secret_encrypted TEXT NOT NULL,
    credential_revision BIGINT NOT NULL DEFAULT 1 CHECK (credential_revision >= 1),
    sort_order BIGINT NOT NULL,
    is_primary BIGINT NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
    last_tested_at TIMESTAMPTZ,
    last_test_reason TEXT,
    created_by_user_id TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE UNIQUE INDEX ps_idx_drive_accounts_identity
    ON ps_drive_accounts (kind, email, key_id);
CREATE UNIQUE INDEX ps_idx_drive_accounts_primary
    ON ps_drive_accounts (is_primary)
    WHERE is_primary = 1;

-- The folder of each chosen shared drive that the instance may work in. Ids
-- are what is used; the names are only shown.
CREATE TABLE ps_drive_roots (
    drive_id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    drive_name TEXT NOT NULL,
    folder_id TEXT COLLATE "C" NOT NULL,
    folder_name TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);
