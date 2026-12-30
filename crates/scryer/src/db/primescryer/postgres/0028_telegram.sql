-- SOMA_PENDENTE_0028
-- One instance account. Neither credential is included in portable backups.
CREATE TABLE ps_telegram_account (
    id BIGINT PRIMARY KEY NOT NULL CHECK (id = 1),
    revision BIGINT NOT NULL CHECK (revision > 0),
    api_encrypted TEXT NOT NULL,
    session_encrypted TEXT,
    public_name TEXT,
    state TEXT NOT NULL CHECK (state IN ('CONNECTED', 'DISCONNECTED')),
    last_error TEXT,
    updated_at TIMESTAMPTZ NOT NULL,
    CHECK ((state = 'CONNECTED') = (session_encrypted IS NOT NULL))
);

-- Keep departed peers and their operator choices. The store rolls back any
-- page that would take this bounded inventory past 10,000 distinct peers.
CREATE TABLE ps_telegram_channels (
    id BIGINT PRIMARY KEY NOT NULL,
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
    library_id TEXT,
    generation TEXT NOT NULL,
    last_message_at TIMESTAMPTZ,
    seen_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX ps_idx_telegram_name ON ps_telegram_channels (sort_name, id);
CREATE INDEX ps_idx_telegram_level ON ps_telegram_channels (level, sort_name, id);
CREATE INDEX ps_idx_telegram_kind ON ps_telegram_channels (kind, sort_name, id);
CREATE INDEX ps_idx_telegram_enabled ON ps_telegram_channels (enabled, sort_name, id);
