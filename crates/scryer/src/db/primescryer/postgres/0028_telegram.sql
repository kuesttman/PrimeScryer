-- One instance account. Neither credential is included in portable backups.
CREATE TABLE ps_telegram_account (
    id BIGINT PRIMARY KEY NOT NULL CHECK (id = 1),
    revision BIGINT NOT NULL CHECK (revision > 0),
    api_encrypted TEXT NOT NULL,
    session_encrypted TEXT,
    account_id BIGINT,
    wait_until TIMESTAMPTZ,
    public_name TEXT,
    state TEXT NOT NULL CHECK (state IN ('CONNECTED', 'DISCONNECTED', 'REVOCATION_PENDING')),
    last_error TEXT,
    updated_at TIMESTAMPTZ NOT NULL,
    CHECK ((state <> 'DISCONNECTED') = (session_encrypted IS NOT NULL)),
    CHECK (state <> 'CONNECTED' OR account_id IS NOT NULL)
);

-- Keep departed peers and their operator choices. The store rolls back any
-- page that would take this bounded inventory past 10,000 distinct peers per account.
CREATE TABLE ps_telegram_channels (
    account_id BIGINT NOT NULL,
    id BIGINT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('CHANNEL', 'GROUP')),
    name TEXT NOT NULL,
    sort_name TEXT COLLATE "C" NOT NULL,
    username TEXT,
    restricted BIGINT NOT NULL DEFAULT 0 CHECK (restricted IN (0, 1)),
    videos BIGINT,
    documents BIGINT,
    inexact BIGINT NOT NULL DEFAULT 0 CHECK (inexact IN (0, 1)),
    level TEXT NOT NULL CHECK (level IN ('SUGGESTED', 'MAYBE', 'NONE')),
    content TEXT NOT NULL CHECK (content IN ('MOVIES', 'SERIES', 'ANIME', 'NOVELAS', 'CARTOONS', 'MIXED')),
    score BIGINT NOT NULL DEFAULT 0,
    reasons TEXT NOT NULL,
    present BIGINT NOT NULL DEFAULT 1 CHECK (present IN (0, 1)),
    enabled BIGINT NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    -- A switch suspends activation until this account sees the dialog again.
    resume_enabled BIGINT NOT NULL DEFAULT 0 CHECK (resume_enabled IN (0, 1)),
    library_id TEXT,
    generation TEXT NOT NULL,
    last_message_at TIMESTAMPTZ,
    seen_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (account_id, id)
);

CREATE INDEX ps_idx_telegram_name ON ps_telegram_channels (account_id, sort_name, id);
CREATE INDEX ps_idx_telegram_level ON ps_telegram_channels (account_id, level, sort_name, id);
CREATE INDEX ps_idx_telegram_kind ON ps_telegram_channels (account_id, kind, sort_name, id);
CREATE INDEX ps_idx_telegram_enabled ON ps_telegram_channels (account_id, enabled, sort_name, id);
CREATE INDEX ps_idx_telegram_library ON ps_telegram_channels (library_id);
