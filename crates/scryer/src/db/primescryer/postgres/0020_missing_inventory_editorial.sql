-- Catalog identities are validated and retired in the catalog transactions.
CREATE TABLE ps_missing_priorities (
    scope_key TEXT NOT NULL PRIMARY KEY,
    title_id TEXT NOT NULL,
    episode_id TEXT,
    updated_by TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    CHECK (scope_key = CASE WHEN episode_id IS NULL THEN 'movie:' || title_id
                            ELSE 'episode:' || episode_id END)
);

CREATE INDEX ps_idx_missing_priorities_title ON ps_missing_priorities (title_id, scope_key);
CREATE INDEX ps_idx_missing_priorities_episode ON ps_missing_priorities (episode_id);

-- File IDs are historical identities. A catalog removal must preserve the review.
CREATE TABLE ps_missing_movie_file_reviews (
    title_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    size_bytes BIGINT NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('CUT_CONFIRMED', 'CAM_REJECTED')),
    recorded_by TEXT NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (title_id, file_id)
);

CREATE INDEX ps_idx_missing_movie_file_reviews_recent
    ON ps_missing_movie_file_reviews (title_id, recorded_at DESC, file_id DESC);
CREATE INDEX ps_idx_missing_movie_file_reviews_file ON ps_missing_movie_file_reviews (file_id);
