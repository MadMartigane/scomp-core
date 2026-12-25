-- Seed the Vibe ACP harness so fresh and upgraded instances can route to vibe-acp.
-- env_json carries a placeholder VIBE_HOME: the value is install-specific (absolute
-- path of <workspace>/harnesses/vibe) and is written by `cargo xtask init` via
-- Store::harness_update_with_env. Until init runs (or the admin UI edits env),
-- the placeholder is intentionally visible. INSERT OR IGNORE keeps re-runs idempotent.
INSERT OR IGNORE INTO acp_harnesses (
    name, command, args_json, env_json, enabled, created_at, updated_at
) VALUES (
    'vibe',
    'vibe-acp',
    '[]',
    '{"VIBE_HOME":"__VIBE_HOME_PENDING_INIT__"}',
    1,
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
);
