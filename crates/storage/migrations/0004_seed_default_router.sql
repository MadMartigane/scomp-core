-- Seed default ACP harnesses, router policy default harness, and system routing rule
-- so fresh instances have a working out-of-the-box configuration in SQLite.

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
SET default_harness = 'agy',
    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE id = 1 AND default_harness IS NULL;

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
) VALUES (
    'system-ask-agent',
    0,
    '[]',
    '["ask_agent"]',
    '[]',
    'agy',
    '[]',
    'system',
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
);
