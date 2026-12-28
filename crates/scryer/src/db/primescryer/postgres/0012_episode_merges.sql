CREATE TABLE ps_episode_merges (
    id TEXT PRIMARY KEY NOT NULL,
    run_id TEXT NOT NULL,
    title_id TEXT NOT NULL,
    pair_order BIGINT NOT NULL,
    run_size BIGINT NOT NULL,
    group_size BIGINT NOT NULL,
    from_episode_id TEXT NOT NULL,
    into_episode_id TEXT NOT NULL,
    removed_row TEXT NOT NULL,
    removed_links TEXT NOT NULL,
    kept_links_before TEXT,
    kept_links_after TEXT,
    file_links_after TEXT,
    disc_links TEXT NOT NULL,
    origin TEXT NOT NULL CHECK (origin IN ('operator', 'automatic')),
    requested_by TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    undone_at TIMESTAMPTZ,
    CHECK ((origin = 'operator') = (requested_by IS NOT NULL))
);

CREATE INDEX ps_idx_episode_merges_title_created
    ON ps_episode_merges (title_id, created_at, id);
CREATE INDEX ps_idx_episode_merges_created
    ON ps_episode_merges (created_at, id);
CREATE UNIQUE INDEX ps_idx_episode_merges_run_order
    ON ps_episode_merges (title_id, run_id, pair_order);
CREATE INDEX ps_idx_episode_merges_run_kept
    ON ps_episode_merges (title_id, run_id, into_episode_id, pair_order);

-- The operator's choice outlives the history used to restore the pair.
CREATE TABLE ps_episode_merge_kept_apart (
    title_id TEXT NOT NULL,
    first_episode_id TEXT NOT NULL,
    second_episode_id TEXT NOT NULL,
    PRIMARY KEY (title_id, first_episode_id, second_episode_id)
);
