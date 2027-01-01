-- SQLite already orders both item_id columns and the 0034 index by bytes.
CREATE UNIQUE INDEX IF NOT EXISTS ps_idx_telegram_item_id
    ON ps_telegram_files (item_id COLLATE BINARY);
