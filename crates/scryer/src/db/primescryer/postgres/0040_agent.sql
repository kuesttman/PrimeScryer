-- Prices are millionths of a dollar per million tokens. The product of a
-- price and a token count is an integer in trillionths of a dollar.
CREATE TABLE ps_agent_engines (
    id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    endpoint TEXT,
    model TEXT NOT NULL,
    key_encrypted TEXT,
    input_price BIGINT NOT NULL CHECK (input_price >= 0),
    cache_read_price BIGINT NOT NULL CHECK (cache_read_price >= 0),
    cache_write_price BIGINT NOT NULL CHECK (cache_write_price >= 0),
    output_price BIGINT NOT NULL CHECK (output_price >= 0),
    enabled BIGINT NOT NULL CHECK (enabled IN (0,1)),
    is_default BIGINT NOT NULL CHECK (is_default IN (0,1)),
    fallback BIGINT NOT NULL CHECK (fallback IN (0,1)),
    CHECK (is_default + fallback <= 1)
);
CREATE UNIQUE INDEX ps_agent_default ON ps_agent_engines(is_default) WHERE is_default = 1;
CREATE UNIQUE INDEX ps_agent_fallback ON ps_agent_engines(fallback) WHERE fallback = 1;

CREATE TABLE ps_agent_limits (
    id BIGINT NOT NULL PRIMARY KEY CHECK (id = 1),
    monthly BIGINT NOT NULL CHECK (monthly >= 0),
    per_user BIGINT NOT NULL CHECK (per_user >= 0),
    per_conversation BIGINT NOT NULL CHECK (per_conversation >= 0),
    tool_turns BIGINT NOT NULL CHECK (tool_turns BETWEEN 1 AND 32),
    admins_migrated BIGINT NOT NULL DEFAULT 0
);
INSERT INTO ps_agent_limits (id, monthly, per_user, per_conversation, tool_turns)
    VALUES (1, 10000000000000, 10000000000000, 10000000000000, 8);

-- One current-month counter per user, replaced on rollover. Per-engine
-- monthly totals are retained for billing even after a chat expires.
CREATE TABLE ps_agent_user_cost (
    user_id TEXT NOT NULL PRIMARY KEY,
    month TEXT NOT NULL,
    cost BIGINT NOT NULL CHECK (cost >= 0)
);
CREATE TABLE ps_agent_usage (
    month TEXT NOT NULL,
    engine_id TEXT NOT NULL,
    input_tokens BIGINT NOT NULL,
    cache_read BIGINT NOT NULL,
    cache_write BIGINT NOT NULL,
    output_tokens BIGINT NOT NULL,
    unknown_calls BIGINT NOT NULL CHECK (unknown_calls >= 0),
    cost BIGINT NOT NULL CHECK (cost >= 0),
    PRIMARY KEY (month, engine_id)
);

-- Housekeeping prunes inactive conversations as units under history
-- retention. Budgets and sequence numbers survive a process restart.
CREATE TABLE ps_agent_conversations (
    id TEXT NOT NULL PRIMARY KEY,
    user_id TEXT NOT NULL,
    state TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    message_count BIGINT NOT NULL DEFAULT 0,
    payload_bytes BIGINT NOT NULL DEFAULT 0,
    cost BIGINT NOT NULL DEFAULT 0 CHECK (cost >= 0)
);
CREATE INDEX ps_agent_chats_by_user ON ps_agent_conversations(user_id, updated_at DESC, id);
CREATE INDEX ps_agent_chats_by_age ON ps_agent_conversations(updated_at) WHERE state <> 'RUNNING';
CREATE INDEX ps_agent_active_chats ON ps_agent_conversations(state) WHERE state = 'RUNNING';
CREATE TABLE ps_agent_messages (
    conversation_id TEXT NOT NULL REFERENCES ps_agent_conversations(id) ON DELETE CASCADE,
    seq BIGINT NOT NULL,
    role TEXT NOT NULL,
    body TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (conversation_id, seq)
);
CREATE TABLE ps_agent_actions (
    id TEXT NOT NULL PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES ps_agent_conversations(id) ON DELETE CASCADE,
    operation TEXT NOT NULL,
    state TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX ps_agent_actions_by_chat ON ps_agent_actions(conversation_id, created_at, id);
CREATE INDEX ps_agent_active_actions ON ps_agent_actions(conversation_id) WHERE state = 'RUNNING';
