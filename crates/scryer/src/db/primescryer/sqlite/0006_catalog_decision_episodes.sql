CREATE INDEX ps_idx_catalog_decision_episodes
    ON ps_catalog_review_decisions (target_title_id, target_episode_id)
    WHERE target_episode_id IS NOT NULL;

CREATE INDEX ps_idx_offer_downloads_open_title
    ON ps_catalog_offer_downloads (target_title_id)
    WHERE closed_at IS NULL;
