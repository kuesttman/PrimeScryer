-- Derived data shares the history retention and backup boundary. A NULL
-- comparison sequence queues a visible item. Revision fences concurrent edits.
ALTER TABLE ps_telegram_files ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE ps_telegram_files ADD COLUMN checked_sequence INTEGER;
ALTER TABLE ps_telegram_files ADD COLUMN facet_mask INTEGER;
ALTER TABLE ps_telegram_files ADD COLUMN lookup_form TEXT;
ALTER TABLE ps_telegram_files ADD COLUMN search_text TEXT;
ALTER TABLE ps_telegram_files ADD COLUMN file_kind TEXT NOT NULL DEFAULT 'UNKNOWN';
ALTER TABLE ps_telegram_files ADD COLUMN situation TEXT NOT NULL DEFAULT 'UNKNOWN';
ALTER TABLE ps_telegram_files ADD COLUMN match_reason TEXT NOT NULL DEFAULT 'TELEGRAM_PENDING';
ALTER TABLE ps_telegram_files ADD COLUMN matched_title_id TEXT;
ALTER TABLE ps_telegram_files ADD COLUMN episode_ids TEXT;
ALTER TABLE ps_telegram_files ADD COLUMN total_size INTEGER;

UPDATE ps_telegram_files SET situation = status, match_reason = 'TELEGRAM_' || status
    WHERE status IN ('INCOMPLETE', 'DELETED');

CREATE INDEX ps_idx_telegram_unparsed ON ps_telegram_files (account_id, channel_id, message_id) WHERE search_text IS NULL;
CREATE INDEX ps_idx_telegram_feed ON ps_telegram_files (account_id, message_id DESC, channel_id) WHERE status <> 'PART';
CREATE INDEX ps_idx_telegram_situation ON ps_telegram_files (account_id, situation, message_id DESC, channel_id) WHERE status <> 'PART';
CREATE INDEX ps_idx_telegram_channel_situation ON ps_telegram_files (account_id, channel_id, situation, message_id DESC) WHERE status <> 'PART';
CREATE INDEX ps_idx_telegram_file_kind ON ps_telegram_files (account_id, file_kind, message_id DESC, channel_id) WHERE status <> 'PART';
CREATE INDEX ps_idx_telegram_channel_kind ON ps_telegram_files (account_id, channel_id, file_kind, message_id DESC) WHERE status <> 'PART';
CREATE INDEX ps_idx_telegram_check ON ps_telegram_files (account_id, checked_sequence, channel_id, message_id) WHERE status <> 'PART';
CREATE INDEX ps_idx_telegram_facets ON ps_telegram_files (account_id, facet_mask, channel_id, message_id) WHERE status = 'COMPLETE';
CREATE INDEX ps_idx_telegram_form ON ps_telegram_files (account_id, lookup_form, checked_sequence) WHERE status = 'COMPLETE';

-- A rename or removal can resolve an ambiguity even when the old search
-- term has gone. Reuse the bounded candidate slots for each message. Slots
-- from previous revisions are inert and share the message's lifetime.
CREATE TABLE ps_telegram_candidates (
    account_id INTEGER NOT NULL,
    channel_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    slot INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    title_id TEXT NOT NULL,
    checked_sequence INTEGER NOT NULL,
    PRIMARY KEY (account_id, channel_id, message_id, slot),
    FOREIGN KEY (account_id, channel_id, message_id)
        REFERENCES ps_telegram_files(account_id, channel_id, message_id) ON DELETE CASCADE
);
CREATE INDEX ps_idx_telegram_candidate_title ON ps_telegram_candidates (account_id, title_id, checked_sequence);
