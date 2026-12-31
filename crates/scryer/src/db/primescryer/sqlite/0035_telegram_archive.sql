ALTER TABLE ps_telegram_channels
    ADD COLUMN archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1));

CREATE INDEX ps_idx_telegram_archived ON ps_telegram_channels (account_id, archived, sort_name, id);
