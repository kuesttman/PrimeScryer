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
    version BIGINT NOT NULL DEFAULT 1,
    phase TEXT NOT NULL DEFAULT 'CLASSIFY' CHECK (phase IN ('CLASSIFY', 'RESET', 'DISCOVER', 'REPLAY')),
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
    position BIGINT NOT NULL,
    candidate TEXT NOT NULL,
    base_coverage TEXT,
    base_destination TEXT,
    replay_version BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (batch_id, sequence),
    UNIQUE (batch_id, position),
    FOREIGN KEY (batch_id, sequence) REFERENCES ps_intake_items (batch_id, sequence) ON DELETE CASCADE,
    FOREIGN KEY (batch_id, group_id) REFERENCES ps_intake_groups (batch_id, id) ON DELETE CASCADE
);
CREATE INDEX ps_intake_plan_items_group ON ps_intake_plan_items (batch_id, group_id, sequence);
CREATE INDEX ps_intake_plan_items_decision ON ps_intake_plan_items (batch_id, decision);
CREATE INDEX ps_intake_plan_items_coverage ON ps_intake_plan_items (batch_id, coverage_key, position)
    WHERE coverage_key IS NOT NULL;
CREATE INDEX ps_intake_plan_items_fingerprint
    ON ps_intake_plan_items (batch_id, coverage_key, content_md5, position)
    WHERE content_md5 IS NOT NULL;
CREATE INDEX ps_intake_plan_items_destination ON ps_intake_plan_items (batch_id, destination_key, position)
    WHERE destination_key IS NOT NULL;

-- Replay keys live only while a correction is pending or until its batch is pruned.
CREATE TABLE ps_intake_replay_keys (
    batch_id TEXT NOT NULL REFERENCES ps_intake_plans (batch_id) ON DELETE CASCADE,
    kind BIGINT NOT NULL CHECK (kind IN (0, 1, 2)),
    key TEXT NOT NULL,
    after_position BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (batch_id, kind, key)
);
CREATE INDEX ps_intake_plan_items_base_coverage
    ON ps_intake_plan_items (batch_id, base_coverage, position) WHERE base_coverage IS NOT NULL;
CREATE INDEX ps_intake_plan_items_base_destination
    ON ps_intake_plan_items (batch_id, base_destination, position) WHERE base_destination IS NOT NULL;
CREATE INDEX ps_intake_plan_items_replay
    ON ps_intake_plan_items (batch_id, replay_version, position) WHERE replay_version > 0;
