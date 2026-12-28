-- Receipts survive reversions and event retention so a retry returns the
-- original result, including when every input row was refused.
CREATE TABLE ps_episode_file_segment_batches (
    id TEXT PRIMARY KEY NOT NULL,
    requested_by TEXT NOT NULL,
    request_id TEXT NOT NULL,
    request_fingerprint TEXT NOT NULL,
    result_rows TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    UNIQUE (requested_by, request_id)
);

-- Catalog IDs are historical identities. Explicit deletion of a media file or
-- title leaves its receipt and snapshots available for a refused reversal.
CREATE TABLE ps_episode_file_segments (
    id TEXT PRIMARY KEY NOT NULL,
    batch_id TEXT NOT NULL REFERENCES ps_episode_file_segment_batches(id),
    row_number INTEGER NOT NULL,
    title_id TEXT NOT NULL,
    library_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    file_path TEXT NOT NULL,
    profile_slot TEXT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision >= 1),
    created_at TIMESTAMPTZ NOT NULL,
    reverted_at TIMESTAMPTZ
);

CREATE UNIQUE INDEX ps_idx_episode_file_segments_active
    ON ps_episode_file_segments (file_id) WHERE reverted_at IS NULL;
CREATE INDEX ps_idx_episode_file_segments_batch
    ON ps_episode_file_segments (batch_id, id);

CREATE TABLE ps_episode_file_segment_links (
    segment_id TEXT NOT NULL REFERENCES ps_episode_file_segments(id),
    snapshot TEXT NOT NULL CHECK (snapshot IN ('before', 'after')),
    ordinal INTEGER NOT NULL,
    episode_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('primary', 'additional')),
    is_filler BOOLEAN NOT NULL,
    PRIMARY KEY (segment_id, snapshot, ordinal)
);

CREATE INDEX ps_idx_episode_file_segment_links_episode
    ON ps_episode_file_segment_links (episode_id, segment_id);

-- Segment remaps live as long as their undoable merge history.
CREATE TABLE ps_episode_file_segment_merge_links (
    merge_id TEXT NOT NULL REFERENCES ps_episode_merges(id) ON DELETE CASCADE,
    segment_id TEXT NOT NULL,
    snapshot TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    file_id TEXT NOT NULL,
    PRIMARY KEY (merge_id, segment_id, snapshot, ordinal),
    FOREIGN KEY (segment_id, snapshot, ordinal)
        REFERENCES ps_episode_file_segment_links(segment_id, snapshot, ordinal)
);
