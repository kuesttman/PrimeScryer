ALTER TABLE ps_catalog_source_accounts ADD COLUMN provider_expires_at TIMESTAMPTZ;
ALTER TABLE ps_catalog_source_accounts ADD COLUMN provider_connections INTEGER CHECK (provider_connections > 0);
ALTER TABLE ps_catalog_source_accounts ADD COLUMN provider_active INTEGER CHECK (provider_active >= 0);
ALTER TABLE ps_catalog_source_accounts ADD COLUMN provider_status TEXT CHECK (provider_status IN ('active', 'expired', 'blocked', 'unknown'));
