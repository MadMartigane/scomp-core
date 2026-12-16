CREATE TABLE acp_harnesses (
    name TEXT PRIMARY KEY,
    command TEXT NOT NULL,
    args_json TEXT NOT NULL DEFAULT '[]',
    -- Stored unencrypted as plaintext JSON so runtime harness spawning can inject env vars;
    -- OS file permissions / disk encryption protect the SQLite file at rest, while admin HTTP APIs
    -- redact values on read and support write-only preservation on update.
    env_json TEXT NOT NULL DEFAULT '{}',
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    workdir TEXT,
    turn_timeout_secs INTEGER CHECK (turn_timeout_secs IS NULL OR turn_timeout_secs >= 1),
    permission_default TEXT CHECK (permission_default IS NULL OR permission_default IN ('reject', 'allow')),
    cap_domains_json TEXT NOT NULL DEFAULT '[]',
    cap_tags_json TEXT NOT NULL DEFAULT '[]',
    cap_languages_json TEXT NOT NULL DEFAULT '[]',
    cap_priority INTEGER NOT NULL DEFAULT 0,
    cap_max_concurrent_sessions INTEGER CHECK (cap_max_concurrent_sessions IS NULL OR cap_max_concurrent_sessions >= 1),
    hc_interval_secs INTEGER NOT NULL DEFAULT 30 CHECK (hc_interval_secs >= 1),
    hc_failure_threshold INTEGER NOT NULL DEFAULT 3 CHECK (hc_failure_threshold >= 1),
    hc_cooldown_secs INTEGER NOT NULL DEFAULT 60 CHECK (hc_cooldown_secs >= 1),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE router_config (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    strategy TEXT NOT NULL DEFAULT 'capability_first' CHECK (strategy IN ('capability_first', 'rules_only', 'default_only')),
    default_harness TEXT REFERENCES acp_harnesses(name) ON DELETE RESTRICT ON UPDATE RESTRICT,
    allow_conversation_reroute INTEGER NOT NULL DEFAULT 0 CHECK (allow_conversation_reroute IN (0, 1)),
    classifier_kind TEXT NOT NULL DEFAULT 'rules' CHECK (classifier_kind IN ('rules', 'external_http', 'composite')),
    classifier_timeout_ms INTEGER NOT NULL DEFAULT 500 CHECK (classifier_timeout_ms >= 1),
    classifier_endpoint TEXT,
    audit_channel_capacity INTEGER NOT NULL DEFAULT 1024 CHECK (audit_channel_capacity >= 1),
    audit_drop_policy TEXT NOT NULL DEFAULT 'drop_newest' CHECK (audit_drop_policy IN ('drop_newest', 'block_with_timeout')),
    audit_block_timeout_ms INTEGER NOT NULL DEFAULT 50 CHECK (audit_block_timeout_ms >= 1),
    audit_sinks_json TEXT NOT NULL DEFAULT '["tracing_json"]',
    audit_batch_size INTEGER NOT NULL DEFAULT 64 CHECK (audit_batch_size >= 1),
    audit_flush_interval_ms INTEGER NOT NULL DEFAULT 500 CHECK (audit_flush_interval_ms >= 1),
    updated_at TEXT NOT NULL
);

INSERT INTO router_config (id, updated_at)
VALUES (1, strftime('%Y-%m-%dT%H:%M:%fZ','now'));

CREATE TABLE router_rules (
    id TEXT PRIMARY KEY,
    position INTEGER NOT NULL DEFAULT 0,
    match_domains_json TEXT NOT NULL DEFAULT '[]',
    match_keywords_json TEXT NOT NULL DEFAULT '[]',
    match_mime_types_json TEXT NOT NULL DEFAULT '[]',
    target_harness TEXT NOT NULL REFERENCES acp_harnesses(name) ON DELETE RESTRICT ON UPDATE RESTRICT,
    fallback_harnesses_json TEXT NOT NULL DEFAULT '[]',
    timeout_secs INTEGER CHECK (timeout_secs IS NULL OR timeout_secs >= 1),
    permission_override TEXT CHECK (permission_override IS NULL OR permission_override IN ('reject', 'allow')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_router_rules_position ON router_rules (position, id);
