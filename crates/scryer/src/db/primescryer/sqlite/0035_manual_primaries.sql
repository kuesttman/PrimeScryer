-- One operator choice per title, coverage and quality profile. An empty
-- scope denotes a movie. The file-data sweep prunes orphaned choices.
CREATE TABLE ps_manual_primaries (
    title_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    profile_slot TEXT NOT NULL,
    file_id TEXT NOT NULL,
    PRIMARY KEY (title_id, scope, profile_slot)
);
CREATE INDEX ps_idx_manual_primaries_file ON ps_manual_primaries (file_id);
CREATE INDEX ps_idx_episode_file_segments_file ON ps_episode_file_segments (file_id);
