-- What a media file's release name said, one row per catalog file, kept after
-- the file is renamed. No foreign key: the track never references upstream
-- tables, so the store removes a row with the catalog file it describes.
CREATE TABLE ps_media_file_release (
    media_file_id TEXT PRIMARY KEY NOT NULL,
    original_name TEXT NOT NULL,
    name_source TEXT NOT NULL CHECK (name_source IN ('download', 'history', 'current')),
    release_group TEXT,
    streaming_service TEXT,
    source TEXT,
    edition TEXT,
    resolution TEXT,
    declared_audio TEXT,
    declared_audio_channels TEXT,
    is_remux INTEGER NOT NULL CHECK (is_remux IN (0, 1)),
    origin TEXT NOT NULL CHECK (origin IN ('scan', 'import', 'history', 'backfill')),
    size_bytes INTEGER NOT NULL,
    source_signature_scheme TEXT,
    source_signature_value TEXT
);

-- A row here says every file cataloged before the table has its data. A
-- restore clears it, so the files it brought back are read again.
CREATE TABLE ps_media_file_release_backfill (
    name TEXT PRIMARY KEY NOT NULL
);
