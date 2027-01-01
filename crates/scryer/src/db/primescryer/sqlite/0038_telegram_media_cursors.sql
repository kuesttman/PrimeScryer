-- old_before remains the exclusive video cursor. A legacy window covered
-- both indexes down to the same message, including any album boundary.
ALTER TABLE ps_telegram_history ADD COLUMN document_before INTEGER NOT NULL DEFAULT 0;
ALTER TABLE ps_telegram_history ADD COLUMN videos_done INTEGER NOT NULL DEFAULT 0 CHECK (videos_done IN (0, 1));

UPDATE ps_telegram_history SET document_before = old_before, videos_done = exhausted;
