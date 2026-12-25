CREATE INDEX ps_idx_catalog_decisions_target
    ON ps_catalog_review_decisions (target_title_id, source_id, offer_key)
    WHERE decision = 'accept' AND target_episode_id IS NULL;
