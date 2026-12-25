CREATE INDEX ps_idx_catalog_decision_episodes
    ON ps_catalog_review_decisions (target_title_id, target_episode_id)
    WHERE target_episode_id IS NOT NULL;
