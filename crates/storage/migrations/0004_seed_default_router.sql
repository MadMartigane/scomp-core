-- Seed default ACP harnesses, router policy default harness, and a default routing rule
-- so fresh instances have a working out-of-the-box configuration in SQLite.

ALTER TABLE acp_harnesses ADD COLUMN model TEXT;

INSERT OR IGNORE INTO acp_harnesses (
    name,
    command,
    args_json,
    env_json,
    enabled,
    created_at,
    updated_at
) VALUES
    (
        'agy',
        'agy',
        '["acp"]',
        '{}',
        1,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    ),
    (
        'omp',
        'omp',
        '["acp"]',
        '{}',
        1,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    );

UPDATE router_config
SET default_harness = (
        SELECT name
        FROM acp_harnesses
        WHERE enabled = 1
        ORDER BY CASE name WHEN 'agy' THEN 0 WHEN 'omp' THEN 1 ELSE 2 END, name
        LIMIT 1
    ),
    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE id = 1
  AND default_harness IS NULL
  AND EXISTS (SELECT 1 FROM acp_harnesses WHERE enabled = 1);

INSERT OR IGNORE INTO router_rules (
    id,
    position,
    match_domains_json,
    match_keywords_json,
    match_mime_types_json,
    target_harness,
    fallback_harnesses_json,
    origin,
    created_at,
    updated_at
)
SELECT
    'system-ask-agent',
    0,
    '[]',
    '["ask_assistant"]',
    '[]',
    default_harness,
    '[]',
    'user',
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
