CREATE TABLE IF NOT EXISTS task_types (
    name TEXT PRIMARY KEY CHECK (length(name) > 0),
    acp_command TEXT CHECK (
        acp_command IS NULL OR (
            substr(acp_command, 1, 1) = '/'
            AND instr(acp_command, char(10)) = 0
            AND instr(acp_command, char(13)) = 0
        )
    ),
    description TEXT NOT NULL CHECK (length(trim(description)) > 0),
    ttl_secs INTEGER CHECK (ttl_secs IS NULL OR ttl_secs >= 1),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

INSERT OR IGNORE INTO task_types (
    name, acp_command, description, ttl_secs, enabled, created_at, updated_at
) VALUES
    (
        'ask',
        NULL,
        'Technical questions, code inspection, debugging, architecture discussions, or system operations outside a formal build workflow.',
        NULL,
        1,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    ),
    (
        'clarify',
        '/clarify',
        'Frame and refine a new feature, refactor, or bug fix via read-only exploration into an alignment brief and stop for user validation.',
        NULL,
        1,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    ),
    (
        'ship',
        '/ship',
        'Execute a validated clarify brief or explicitly approved coding task end-to-end on a dedicated feature branch.',
        NULL,
        1,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    );
