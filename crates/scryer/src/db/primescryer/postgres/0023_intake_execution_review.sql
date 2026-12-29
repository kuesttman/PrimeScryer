ALTER TABLE ps_intake_items ADD COLUMN drive_parent_id TEXT;
ALTER TABLE ps_intake_items ADD COLUMN drive_mime_type TEXT;
ALTER TABLE ps_intake_items ADD COLUMN drive_version TEXT;

CREATE TABLE ps_intake_exec_reviews (
    id TEXT NOT NULL PRIMARY KEY,
    batch_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    inventory_revision BIGINT NOT NULL,
    plan_version BIGINT NOT NULL,
    selection_version BIGINT NOT NULL DEFAULT 1,
    state TEXT NOT NULL CHECK (state IN ('BUILDING', 'READY', 'SEALED', 'STALE', 'FAILED')),
    cursor BIGINT NOT NULL DEFAULT 0,
    context TEXT NOT NULL,
    reason_code TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    available_at TIMESTAMPTZ NOT NULL,
    attempts BIGINT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    UNIQUE (owner_id, request_id)
);
CREATE INDEX ps_intake_exec_reviews_expiry ON ps_intake_exec_reviews (expires_at, id);
CREATE INDEX ps_intake_exec_reviews_work ON ps_intake_exec_reviews (available_at, id)
    WHERE state = 'BUILDING';
CREATE UNIQUE INDEX ps_intake_exec_reviews_live ON ps_intake_exec_reviews (batch_id, owner_id)
    WHERE state IN ('BUILDING', 'READY');
CREATE INDEX ps_intake_exec_reviews_account ON ps_intake_exec_reviews (account_id)
    WHERE state IN ('BUILDING', 'READY');
CREATE INDEX ps_intake_exec_reviews_batch_expiry ON ps_intake_exec_reviews (batch_id, owner_id, expires_at);

CREATE TABLE ps_intake_exec_groups (
    review_id TEXT NOT NULL REFERENCES ps_intake_exec_reviews (id) ON DELETE CASCADE,
    group_id TEXT NOT NULL,
    sequence BIGINT NOT NULL,
    source_version BIGINT NOT NULL,
    label TEXT NOT NULL,
    selected INTEGER NOT NULL DEFAULT 0 CHECK (selected IN (0, 1)),
    has_action INTEGER NOT NULL CHECK (has_action IN (0, 1)),
    blocked INTEGER NOT NULL CHECK (blocked IN (0, 1)),
    PRIMARY KEY (review_id, group_id),
    UNIQUE (review_id, sequence)
);
CREATE INDEX ps_intake_exec_groups_selection
    ON ps_intake_exec_groups (review_id, blocked, has_action, selected, sequence);

CREATE TABLE ps_intake_exec_items (
    review_id TEXT NOT NULL,
    sequence BIGINT NOT NULL,
    group_id TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('KEEP', 'ARCHIVE_IDENTICAL', 'PUBLISH')),
    snapshot TEXT NOT NULL,
    reason_code TEXT,
    destination_key TEXT,
    PRIMARY KEY (review_id, sequence),
    FOREIGN KEY (review_id, group_id) REFERENCES ps_intake_exec_groups (review_id, group_id) ON DELETE CASCADE
);
CREATE INDEX ps_intake_exec_items_group ON ps_intake_exec_items (review_id, group_id, sequence);
CREATE INDEX ps_intake_exec_items_action ON ps_intake_exec_items (review_id, action);
CREATE INDEX ps_intake_exec_items_destination ON ps_intake_exec_items (review_id, destination_key)
    WHERE destination_key IS NOT NULL;
