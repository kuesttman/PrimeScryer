-- What a media file's release name said, one row per catalog file, kept after
-- the file is renamed. No foreign key: the track never references upstream
-- tables, so rows of files that left the catalog are removed by the store.
CREATE TABLE ps_media_file_release (
    media_file_id TEXT PRIMARY KEY NOT NULL,
    original_name TEXT NOT NULL,
    name_source TEXT NOT NULL CHECK (name_source IN ('download', 'current')),
    release_group TEXT,
    streaming_service TEXT,
    source TEXT,
    edition TEXT,
    resolution TEXT,
    origin TEXT NOT NULL CHECK (origin IN ('scan', 'import', 'history', 'backfill')),
    size_bytes INTEGER NOT NULL,
    source_signature_scheme TEXT,
    source_signature_value TEXT
);
