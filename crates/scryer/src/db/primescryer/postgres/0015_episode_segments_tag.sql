-- Reserve the system code. A custom tag that already uses it keeps its id,
-- name and assignments, and takes a code built from its own unique id.
UPDATE ps_file_tag_definitions
   SET code = 'EPISODE_SEGMENTS_' || UPPER(REPLACE(id, '-', '_'))
 WHERE code = 'EPISODE_SEGMENTS' AND id <> 'system:episode_segments';

INSERT INTO ps_file_tag_definitions (id, code, color, symbol)
VALUES ('system:episode_segments', 'EPISODE_SEGMENTS', 'purple', 'tag')
ON CONFLICT (id) DO UPDATE SET code = excluded.code, color = excluded.color,
    symbol = excluded.symbol, name = NULL, created_by = NULL;
