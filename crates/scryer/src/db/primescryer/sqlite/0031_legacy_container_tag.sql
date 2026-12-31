-- Reserve the system code. A custom tag that already uses it keeps its id,
-- name and assignments, and takes a code built from its own unique id.
UPDATE ps_file_tag_definitions
   SET code = 'LEGACY_CONTAINER_' || UPPER(REPLACE(id, '-', '_'))
 WHERE code = 'LEGACY_CONTAINER' AND id <> 'system:legacy_container';

INSERT INTO ps_file_tag_definitions (id, code, color, symbol)
VALUES ('system:legacy_container', 'LEGACY_CONTAINER', 'yellow', 'warning')
ON CONFLICT (id) DO UPDATE SET code = excluded.code, color = excluded.color,
    symbol = excluded.symbol, name = NULL, created_by = NULL;
