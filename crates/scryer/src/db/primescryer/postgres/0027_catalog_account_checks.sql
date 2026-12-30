ALTER TABLE ps_catalog_source_accounts ADD COLUMN provider_expires_at TIMESTAMPTZ;
ALTER TABLE ps_catalog_source_accounts ADD COLUMN provider_connections INTEGER CHECK (provider_connections > 0);
ALTER TABLE ps_catalog_source_accounts ADD COLUMN provider_active INTEGER CHECK (provider_active >= 0);
ALTER TABLE ps_catalog_source_accounts ADD COLUMN provider_status TEXT CHECK (provider_status IN ('active', 'expired', 'blocked', 'unknown'));

CREATE INDEX ps_idx_catalog_source_accounts_due
    ON ps_catalog_source_accounts (checked_at, id)
    WHERE enabled = 1 AND url_encrypted IS NOT NULL AND checked_at IS NOT NULL;
