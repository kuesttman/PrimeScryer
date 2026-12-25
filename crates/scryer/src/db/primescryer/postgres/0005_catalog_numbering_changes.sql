-- Episodes created and numbering bridges changed since the last recompute of
-- the catalog comparisons, written in the transaction that changes them. Rows
-- are deleted once the affected comparisons are pending, so the table is
-- empty at rest. The title is upstream's, so it is no foreign key.
CREATE TABLE ps_catalog_numbering_changes (
    id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    title_id TEXT COLLATE "C" NOT NULL,
    bridge_changed INTEGER NOT NULL CHECK (bridge_changed IN (0, 1)),
    created_episodes TEXT NOT NULL
);
