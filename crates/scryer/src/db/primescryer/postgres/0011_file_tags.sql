CREATE TABLE ps_file_tag_definitions (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    code TEXT COLLATE "C" NOT NULL UNIQUE,
    name TEXT,
    color TEXT NOT NULL CHECK (color IN ('gray', 'red', 'orange', 'yellow', 'green', 'blue', 'purple')),
    symbol TEXT NOT NULL CHECK (symbol IN ('tag', 'warning', 'quality', 'codec', 'subtitles', 'language')),
    created_by TEXT,
    CHECK ((created_by IS NULL AND name IS NULL) OR (created_by IS NOT NULL AND name IS NOT NULL))
);

-- Manual uses the empty rule key. Each rule gets its own independent row.
-- File ids are logical references to media_files, cleaned by the catalog writer.
-- Match media_files.id's collation so joins can use its primary key index.
CREATE TABLE ps_file_tag_assignments (
    file_id TEXT NOT NULL,
    tag_id TEXT COLLATE "C" NOT NULL REFERENCES ps_file_tag_definitions (id) ON DELETE CASCADE,
    rule_id TEXT COLLATE "C" NOT NULL,
    measure TEXT,
    measured_value TEXT,
    threshold TEXT,
    assigned_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (file_id, tag_id, rule_id),
    CHECK (
        (rule_id = '' AND measure IS NULL AND measured_value IS NULL AND threshold IS NULL)
        OR (rule_id <> '' AND measure IS NOT NULL)
    )
);

CREATE INDEX ps_idx_file_tag_assignments_tag_file ON ps_file_tag_assignments (tag_id, file_id, rule_id);

INSERT INTO ps_file_tag_definitions (id, code, color, symbol) VALUES
    ('system:missing_medium', 'MISSING_MEDIUM', 'orange', 'warning'),
    ('system:low_quality', 'LOW_QUALITY', 'red', 'quality'),
    ('system:nonstandard_codec', 'NONSTANDARD_CODEC', 'purple', 'codec'),
    ('system:subtitled_only', 'SUBTITLED_ONLY', 'blue', 'subtitles'),
    ('system:unknown_language', 'UNKNOWN_LANGUAGE', 'gray', 'language');
