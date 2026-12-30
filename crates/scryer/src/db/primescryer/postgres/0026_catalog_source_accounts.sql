CREATE TABLE ps_catalog_source_accounts (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    source_id TEXT COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    label TEXT NOT NULL CHECK (length(label) BETWEEN 1 AND 120),
    kind TEXT NOT NULL CHECK (kind IN ('m3u_url', 'xtream')),
    url_encrypted TEXT,
    url_revision BIGINT NOT NULL DEFAULT 0 CHECK (url_revision >= 0),
    expires_at TIMESTAMPTZ,
    expires_origin TEXT CHECK (expires_origin IN ('manual', 'provider')),
    connections INTEGER NOT NULL DEFAULT 1 CHECK (connections BETWEEN 1 AND 50),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    position INTEGER NOT NULL CHECK (position BETWEEN 0 AND 49),
    checked_at TIMESTAMPTZ,
    check_reason TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    CHECK ((expires_at IS NULL) = (expires_origin IS NULL))
);

CREATE INDEX ps_idx_catalog_source_accounts_source_position
    ON ps_catalog_source_accounts (source_id, position, id);

INSERT INTO ps_catalog_source_accounts (
    id, source_id, label, kind, url_encrypted, url_revision, position, created_at, updated_at
)
SELECT 'legacy:' || id, id, name, 'm3u_url', url_encrypted, url_revision, 0, created_at, updated_at
FROM ps_catalog_sources
WHERE origin = 'url' AND url_encrypted IS NOT NULL;
