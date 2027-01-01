-- Both the legacy owner seek and the album seek use [prefix:, prefix;).
-- Keep the unique index and the referencing keys in byte order in every locale.
ALTER TABLE ps_telegram_files ALTER COLUMN item_id TYPE TEXT COLLATE "C";
ALTER TABLE ps_telegram_item_terms ALTER COLUMN item_id TYPE TEXT COLLATE "C";
