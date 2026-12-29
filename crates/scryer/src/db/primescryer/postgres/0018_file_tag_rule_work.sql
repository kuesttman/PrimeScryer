CREATE INDEX ps_idx_file_tag_assignments_rule_file_tag
    ON ps_file_tag_assignments (rule_id, file_id, tag_id);

-- One independent retirement cursor per facet. Evaluation checkpoints
-- use the same work table and are reset by changes to the rule.
CREATE TABLE ps_file_tag_rule_work (
    rule_id TEXT COLLATE "C" NOT NULL CHECK (rule_id <> ''),
    facet TEXT COLLATE "C" NOT NULL CHECK (facet IN ('anime', 'movie', 'series', 'evaluation')),
    cursor TEXT COLLATE "C" NOT NULL,
    PRIMARY KEY (facet, rule_id)
);
