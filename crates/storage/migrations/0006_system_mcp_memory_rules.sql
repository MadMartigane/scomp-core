-- Add execution_mode ('acp_route' | 'mcp_direct'), make target_harness nullable
-- for direct in-process MCP procedures, and seed the 4 read-only shared-memory tools.

CREATE TABLE router_rules_new (
    id TEXT PRIMARY KEY,
    origin TEXT NOT NULL DEFAULT 'user' CHECK (origin IN ('system', 'user')),
    execution_mode TEXT NOT NULL DEFAULT 'acp_route' CHECK (execution_mode IN ('acp_route', 'mcp_direct')),
    position INTEGER NOT NULL DEFAULT 0,
    match_domains_json TEXT NOT NULL DEFAULT '[]',
    match_keywords_json TEXT NOT NULL DEFAULT '[]',
    match_mime_types_json TEXT NOT NULL DEFAULT '[]',
    target_harness TEXT REFERENCES acp_harnesses(name) ON DELETE RESTRICT ON UPDATE RESTRICT,
    fallback_harnesses_json TEXT NOT NULL DEFAULT '[]',
    timeout_secs INTEGER CHECK (timeout_secs IS NULL OR timeout_secs >= 1),
    permission_override TEXT CHECK (permission_override IS NULL OR permission_override IN ('reject', 'allow')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK (
        (execution_mode = 'acp_route' AND target_harness IS NOT NULL)
        OR (execution_mode = 'mcp_direct' AND target_harness IS NULL AND fallback_harnesses_json = '[]')
    )
);

INSERT INTO router_rules_new (
    id,
    origin,
    execution_mode,
    position,
    match_domains_json,
    match_keywords_json,
    match_mime_types_json,
    target_harness,
    fallback_harnesses_json,
    timeout_secs,
    permission_override,
    created_at,
    updated_at
)
SELECT
    id,
    origin,
    'acp_route',
    position,
    match_domains_json,
    match_keywords_json,
    match_mime_types_json,
    target_harness,
    fallback_harnesses_json,
    timeout_secs,
    permission_override,
    created_at,
    updated_at
FROM router_rules;

DROP TABLE router_rules;
ALTER TABLE router_rules_new RENAME TO router_rules;
CREATE INDEX idx_router_rules_position ON router_rules (position, id);

INSERT OR IGNORE INTO router_rules (
    id,
    origin,
    execution_mode,
    position,
    match_domains_json,
    match_keywords_json,
    match_mime_types_json,
    target_harness,
    fallback_harnesses_json,
    timeout_secs,
    permission_override,
    created_at,
    updated_at
) VALUES
    (
        'system-mcp-recall',
        'system',
        'mcp_direct',
        0,
        '["memory"]',
        '["recall"]',
        '[]',
        NULL,
        '[]',
        NULL,
        NULL,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    ),
    (
        'system-mcp-note',
        'system',
        'mcp_direct',
        0,
        '["memory"]',
        '["note"]',
        '[]',
        NULL,
        '[]',
        NULL,
        NULL,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    ),
    (
        'system-mcp-search',
        'system',
        'mcp_direct',
        0,
        '["memory"]',
        '["search"]',
        '[]',
        NULL,
        '[]',
        NULL,
        NULL,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    ),
    (
        'system-mcp-forget',
        'system',
        'mcp_direct',
        0,
        '["memory"]',
        '["forget"]',
        '[]',
        NULL,
        '[]',
        NULL,
        NULL,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    );
