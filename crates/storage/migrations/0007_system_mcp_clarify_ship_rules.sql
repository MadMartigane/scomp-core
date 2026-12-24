-- Seed the clarify and ship MCP tools as ACP-routed routing rules so they surface
-- in the Admin API and Admin UI next to the existing tools. Both rows target the
-- router policy's default harness through the same guarded SELECT pattern as 0004's
-- system-ask-agent seed: they are skipped when no enabled default harness is set.
-- origin = 'user' (coordinator decision D1): a system-origin acp_route row would be
-- read-only (check_rule_mutable_tx) and would permanently block disable/delete of
-- its target harness (ensure_harness_unreferenced_tx).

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
)
SELECT
    'system-mcp-clarify',
    'user',
    'acp_route',
    0,
    '[]',
    '["clarify"]',
    '[]',
    default_harness,
    '[]',
    NULL,
    NULL,
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM router_config
WHERE id = 1
  AND default_harness IS NOT NULL
  AND EXISTS (
      SELECT 1
      FROM acp_harnesses
      WHERE name = router_config.default_harness AND enabled = 1
  );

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
)
SELECT
    'system-mcp-ship',
    'user',
    'acp_route',
    0,
    '[]',
    '["ship"]',
    '[]',
    default_harness,
    '[]',
    NULL,
    NULL,
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM router_config
WHERE id = 1
  AND default_harness IS NOT NULL
  AND EXISTS (
      SELECT 1
      FROM acp_harnesses
      WHERE name = router_config.default_harness AND enabled = 1
  );
