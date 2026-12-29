ALTER TABLE ps_intake_items ADD COLUMN md5 TEXT;
CREATE INDEX ps_intake_items_plan_input ON ps_intake_items (batch_id, sequence)
    WHERE decision = 'INCLUDED' AND target = 'FILE';
CREATE INDEX ps_intake_items_plan_path ON ps_intake_items (batch_id, path)
    WHERE decision = 'INCLUDED' AND target = 'FILE';

CREATE TABLE ps_intake_plans (
    batch_id TEXT PRIMARY KEY NOT NULL REFERENCES ps_intake_batches (id) ON DELETE CASCADE,
    routes TEXT NOT NULL,
    cursor BIGINT NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'RESOLVING' CHECK (state IN ('RESOLVING', 'READY', 'FAILED')),
    group_id TEXT,
    reason TEXT
);
CREATE INDEX ps_intake_plans_pending ON ps_intake_plans (batch_id) WHERE state = 'RESOLVING';

CREATE TABLE ps_intake_groups (
    batch_id TEXT NOT NULL REFERENCES ps_intake_plans (batch_id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence BIGINT NOT NULL,
    label TEXT NOT NULL,
    title_id TEXT,
    version BIGINT NOT NULL DEFAULT 1,
    resolution TEXT,
    PRIMARY KEY (batch_id, id),
    UNIQUE (batch_id, sequence)
);

CREATE TABLE ps_intake_plan_items (
    batch_id TEXT NOT NULL,
    sequence BIGINT NOT NULL,
    group_id TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN (
        'NEW_TITLE', 'NEW_SEASON', 'NEW_EPISODE', 'ADDITIONAL_VERSION', 'IDENTICAL', 'ALREADY_PRESENT', 'KEEP'
    )),
    reason TEXT NOT NULL,
    details TEXT NOT NULL,
    coverage_key TEXT,
    content_md5 TEXT,
    destination_key TEXT,
    PRIMARY KEY (batch_id, sequence),
    FOREIGN KEY (batch_id, sequence) REFERENCES ps_intake_items (batch_id, sequence) ON DELETE CASCADE,
    FOREIGN KEY (batch_id, group_id) REFERENCES ps_intake_groups (batch_id, id) ON DELETE CASCADE
);
CREATE INDEX ps_intake_plan_items_group ON ps_intake_plan_items (batch_id, group_id, sequence);
CREATE INDEX ps_intake_plan_items_decision ON ps_intake_plan_items (batch_id, decision);
CREATE INDEX ps_intake_plan_items_coverage ON ps_intake_plan_items (batch_id, coverage_key, sequence)
    WHERE coverage_key IS NOT NULL;
CREATE INDEX ps_intake_plan_items_fingerprint
    ON ps_intake_plan_items (batch_id, coverage_key, content_md5, sequence)
    WHERE content_md5 IS NOT NULL;
CREATE INDEX ps_intake_plan_items_destination ON ps_intake_plan_items (batch_id, destination_key, sequence)
    WHERE destination_key IS NOT NULL;
