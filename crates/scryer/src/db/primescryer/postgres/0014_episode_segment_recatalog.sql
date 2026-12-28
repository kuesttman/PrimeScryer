ALTER TABLE ps_episode_file_segments ADD COLUMN positions TEXT;
ALTER TABLE ps_episode_file_segments ADD COLUMN protection_ended INTEGER NOT NULL DEFAULT 0;
ALTER TABLE ps_episode_file_segments ADD COLUMN identity_folder TEXT;
ALTER TABLE ps_episode_file_segments ADD COLUMN identity_relative_path TEXT;
ALTER TABLE ps_episode_file_segments ADD COLUMN identity_size BIGINT;
ALTER TABLE ps_episode_file_segments ADD COLUMN identity_full_blake3 TEXT;

CREATE INDEX ps_idx_episode_file_segments_title_page
    ON ps_episode_file_segments (title_id, id);
CREATE INDEX ps_idx_episode_file_segments_relative
    ON ps_episode_file_segments (title_id, identity_size, identity_relative_path)
    WHERE reverted_at IS NULL;
CREATE INDEX ps_idx_episode_file_segments_digest
    ON ps_episode_file_segments (title_id, identity_full_blake3)
    WHERE reverted_at IS NULL AND identity_full_blake3 IS NOT NULL;
