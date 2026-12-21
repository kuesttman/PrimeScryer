-- Look up due active claims and walk live claims in sweep order.
CREATE INDEX ps_idx_lifecycle_claims_active_expiry
    ON lifecycle_claims (expires_at) WHERE state = 'active';
CREATE INDEX ps_idx_lifecycle_claims_live_sweep
    ON lifecycle_claims (created_at, id) WHERE state IN ('dormant', 'active');
CREATE INDEX ps_idx_lifecycle_claims_dormant_sweep
    ON lifecycle_claims (created_at, id) WHERE state = 'dormant';
