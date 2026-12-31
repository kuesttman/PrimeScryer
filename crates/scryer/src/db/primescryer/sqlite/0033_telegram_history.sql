-- Local to the account, excluded from portable backups. Retain history until
-- the owner removes the channel or its account inventory. Logout, absence and
-- disabling preserve it. A deleted message remains as a DELETED row.
CREATE TABLE ps_telegram_history (
    account_id INTEGER NOT NULL,
    channel_id INTEGER NOT NULL,
    high_id INTEGER NOT NULL DEFAULT 0,
    pending_high INTEGER NOT NULL DEFAULT 0,
    new_before INTEGER NOT NULL DEFAULT 0,
    old_before INTEGER NOT NULL DEFAULT 0,
    exhausted INTEGER NOT NULL DEFAULT 0,
    files_read INTEGER NOT NULL DEFAULT 0,
    last_read_at TEXT,
    stop_reason TEXT,
    PRIMARY KEY (account_id, channel_id),
    FOREIGN KEY (account_id, channel_id) REFERENCES ps_telegram_channels(account_id, id) ON DELETE CASCADE
);

CREATE TABLE ps_telegram_files (
    account_id INTEGER NOT NULL,
    channel_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    media TEXT NOT NULL,
    parsed TEXT NOT NULL,
    part_key TEXT,
    part_number INTEGER,
    part_total INTEGER,
    parts INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('COMPLETE', 'INCOMPLETE', 'DELETED', 'PART')),
    PRIMARY KEY (account_id, channel_id, message_id),
    FOREIGN KEY (account_id, channel_id) REFERENCES ps_telegram_channels(account_id, id) ON DELETE CASCADE
);

-- PART rows belong to the newest visible message of a multipart item.
CREATE INDEX ps_idx_telegram_items ON ps_telegram_files (account_id, channel_id, message_id DESC) WHERE status <> 'PART';
CREATE INDEX ps_idx_telegram_status ON ps_telegram_files (account_id, channel_id, status, message_id DESC);
CREATE INDEX ps_idx_telegram_parts ON ps_telegram_files (account_id, channel_id, part_key, status, part_number);
CREATE INDEX ps_idx_telegram_monitored ON ps_telegram_channels (account_id, enabled, present, id);
