//! SQLite storage for Scomp Core: shared memory, conversations and API tokens.
#![forbid(unsafe_code)]

mod conversations;
mod memory;
mod oauth;
mod router_config;
mod task_types;
mod tokens;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::{Connection, TransactionBehavior};
use sha2::{Digest, Sha256};

pub use conversations::Conversation;
pub use memory::MemoryEntry;
pub use oauth::{
    AccessTokenInfo, OAuthClient, OAuthClientInput, OAuthCodeExchange, OAuthCodeInput,
    OAuthTokenPair, OAuthTokenTtl, constant_time_eq, s256_challenge, valid_code_verifier,
    verify_pkce_s256,
};
pub use router_config::{
    AuditDropPolicy, AuditSettings, AuditSinkKind, ClassifierKind, ClassifierSettings,
    ExecutionMode, HarnessCapabilities, HarnessEnvEntry, HarnessEnvUpdate, HarnessHealthCheck,
    HarnessInput, HarnessRecord, HarnessReferences, PermissionMode, RouterConfigInput,
    RouterConfigRecord, RouterRuleInput, RouterRuleRecord, RouterStrategy, RuleOrigin,
};
pub use task_types::{MAX_TTL_SECS, TaskTypeInput, TaskTypeRecord};
pub use tokens::ApiToken;

/// Sector holding the memory shared by the whole assistant in V1.
pub const GLOBAL_SECTOR: &str = "global";

/// Placeholder `VIBE_HOME` value seeded by migration 0008 until `just init` runs.
pub const VIBE_HOME_PLACEHOLDER: &str = "__VIBE_HOME_PENDING_INIT__";

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const WAL_MODE: &str = "wal";
enum Migration {
    Sql(&'static str),
    EnsureColumn {
        table: &'static str,
        column: &'static str,
        definition: &'static str,
    },
}

const MIGRATIONS: &[Migration] = &[
    Migration::Sql(include_str!("../migrations/0001_init.sql")),
    Migration::Sql(include_str!("../migrations/0002_router_config.sql")),
    Migration::Sql(include_str!("../migrations/0003_router_rule_origin.sql")),
    Migration::Sql(include_str!("../migrations/0004_seed_default_router.sql")),
    // Repair v4 databases created before `model` was edited into 0004.
    Migration::EnsureColumn {
        table: "acp_harnesses",
        column: "model",
        definition: "TEXT",
    },
    Migration::Sql(include_str!(
        "../migrations/0006_system_mcp_memory_rules.sql"
    )),
    Migration::Sql(include_str!(
        "../migrations/0007_system_mcp_clarify_ship_rules.sql"
    )),
    Migration::Sql(include_str!("../migrations/0008_seed_vibe_harness.sql")),
    Migration::Sql(include_str!("../migrations/0009_task_types.sql")),
    Migration::Sql(include_str!("../migrations/0010_oauth.sql")),
    Migration::Sql(include_str!(
        "../migrations/0011_acp_harness_idle_timeout.sql"
    )),
];

/// Errors raised by the storage layer.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("cannot create database directory {path}: {source}")]
    CreateDir {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("database lock poisoned")]
    Poisoned,
    #[error("system random generator failed: {0}")]
    Random(String),
    #[error("unexpected journal mode {0}, expected wal")]
    JournalMode(String),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("invalid target: {0}")]
    InvalidTarget(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("invalid stored data: {0}")]
    InvalidData(String),
}

/// Handle on one SQLite connection, cheap to clone and safe to share between tasks.
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    /// Opens (creating it when missing) a WAL database file and migrates it.
    pub fn open(path: &Path) -> Result<Store, StoreError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|source| StoreError::CreateDir {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let journal_mode: String =
            conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case(WAL_MODE) {
            return Err(StoreError::JournalMode(journal_mode));
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::finish_open(conn)
    }

    /// Opens a private in-memory database, mainly for tests.
    pub fn open_in_memory() -> Result<Store, StoreError> {
        Self::finish_open(Connection::open_in_memory()?)
    }

    fn finish_open(mut conn: Connection) -> Result<Store, StoreError> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&mut conn)?;
        Ok(Store {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Returns the schema version stored in `PRAGMA user_version`.
    pub fn schema_version(&self) -> Result<u32, StoreError> {
        self.with_conn(|conn| read_user_version(conn))
    }

    fn with_conn<T>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        operation(&mut conn)
    }
}

fn read_user_version(conn: &Connection) -> Result<u32, StoreError> {
    Ok(conn.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

fn ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in columns {
        if name? == column {
            return Ok(());
        }
    }
    conn.execute_batch(&format!(
        "ALTER TABLE {table} ADD COLUMN {column} {definition};"
    ))?;
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = read_user_version(&transaction)?;
    for (index, migration) in MIGRATIONS.iter().enumerate() {
        let target_version = u32::try_from(index + 1).unwrap_or(u32::MAX);
        if target_version <= version {
            continue;
        }
        match migration {
            Migration::Sql(script) => transaction.execute_batch(script)?,
            Migration::EnsureColumn {
                table,
                column,
                definition,
            } => ensure_column(&transaction, table, column, definition)?,
        }
        transaction.pragma_update(None, "user_version", target_version)?;
    }
    transaction.commit()?;
    Ok(())
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Returns `bytes` random bytes as lowercase hex (two characters per byte).
pub fn random_hex(bytes: usize) -> Result<String, StoreError> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).map_err(|error| StoreError::Random(error.to_string()))?;
    Ok(to_hex(&buffer))
}

/// Returns the lowercase hex SHA-256 of the UTF-8 bytes of `secret`.
pub fn hash_secret(secret: &str) -> String {
    to_hex(&Sha256::digest(secret.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Frozen SHA-256 digests of applied migrations (SQL files and programmatic steps).
    /// Never edit a historical migration in place: append a new migration instead.
    const MIGRATION_CHECKSUMS: &[(&str, &str)] = &[
        (
            "0001_init.sql",
            "006a5d1350673fae22eb646c8f950fe286f25b88cd0f050110e65bfdadc8ae8a",
        ),
        (
            "0002_router_config.sql",
            "1c2be2c92b3f05b0bcd4c01708bbca1bb73ed925fef5892b783b95a3019dd0f3",
        ),
        (
            "0003_router_rule_origin.sql",
            "73e1211df2becb71b17ed90e633183d86e536134b36c048ba0fb3fd407fed330",
        ),
        (
            "0004_seed_default_router.sql",
            "1508967d40cb0aff53e03f1b58234756cad5689b1b42b6045c39f6705dc6592d",
        ),
        (
            "0005_ensure_acp_harnesses_model",
            "37e0fbdcb5906b2cee9f6c3f6d580449c677b9e17623ff5cc99c6524c333a5cc",
        ),
        (
            "0006_system_mcp_memory_rules.sql",
            "ddc277e28c19ede05a2102739c7155e00db65a88dfc1039a598e2f3e645ec30b",
        ),
        (
            "0007_system_mcp_clarify_ship_rules.sql",
            "3954cb6f27f6ea5d30a3ca41dc0407240d028d4c90d9208d517dd81fc8a74d3f",
        ),
        (
            "0008_seed_vibe_harness.sql",
            "c97a5add0f2513a7f1aac85997aa3a8e7c07b990ffc6324d72d29ab3c0c9879d",
        ),
        (
            "0009_task_types.sql",
            "6b1bad5cbcf4878d66ab966323fb70db67cfa3694ecb66af494ceac095aab315",
        ),
        (
            "0010_oauth.sql",
            "c303b2e9fa9ed60242cec93d523ce1853fcff129bfe74ece7d1cc24b81abb686",
        ),
        (
            "0011_acp_harness_idle_timeout.sql",
            "8a893f27b941419b4238fe23065e8b5eeeeb6edeaea572ba13be55675cf0abed",
        ),
    ];

    fn sql_migration(index: usize) -> Result<&'static str, Box<dyn std::error::Error>> {
        match MIGRATIONS.get(index) {
            Some(Migration::Sql(script)) => Ok(script),
            _ => Err(format!("expected SQL migration at index {index}").into()),
        }
    }

    #[test]
    fn applied_migrations_are_immutable() {
        use std::borrow::Cow;

        assert_eq!(
            MIGRATIONS.len(),
            MIGRATION_CHECKSUMS.len(),
            "register a frozen SHA-256 digest in MIGRATION_CHECKSUMS when adding a migration"
        );
        for (migration, (name, expected_sha256)) in
            MIGRATIONS.iter().zip(MIGRATION_CHECKSUMS.iter())
        {
            let payload: Cow<'_, str> = match migration {
                Migration::Sql(script) => Cow::Borrowed(*script),
                Migration::EnsureColumn {
                    table,
                    column,
                    definition,
                } => Cow::Owned(format!("ensure_column|{table}|{column}|{definition}")),
            };
            assert_eq!(
                hash_secret(&payload),
                *expected_sha256,
                "migration {name} was modified in place; never edit an applied migration — append a new one instead"
            );
        }
    }

    #[test]
    fn migration_sets_schema_version() -> TestResult {
        assert_eq!(Store::open_in_memory()?.schema_version()?, 11);
        Ok(())
    }

    #[test]
    fn reopening_a_file_database_keeps_the_version() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("nested").join("scomp.db");
        Store::open(&path)?;
        assert_eq!(Store::open(&path)?.schema_version()?, 11);
        Ok(())
    }

    #[test]
    fn migration_v2_to_v3_backfills_existing_router_rules_as_user() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("v2.db");
        {
            let conn = Connection::open(&path)?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            conn.execute_batch(sql_migration(0)?)?;
            conn.execute_batch(sql_migration(1)?)?;
            conn.pragma_update(None, "user_version", 2_u32)?;
            conn.execute(
                "INSERT INTO acp_harnesses (
                     name, command, args_json, env_json, enabled, workdir,
                     turn_timeout_secs, permission_default, cap_domains_json, cap_tags_json,
                     cap_languages_json, cap_priority, cap_max_concurrent_sessions,
                     hc_interval_secs, hc_failure_threshold, hc_cooldown_secs,
                     created_at, updated_at
                 ) VALUES (
                     'h-v2', 'echo', '[]', '{}', 1, NULL,
                     NULL, NULL, '[]', '[]',
                     '[]', 0, NULL,
                     30, 3, 60,
                     '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z'
                 )",
                [],
            )?;
            conn.execute(
                "INSERT INTO router_rules (
                     id, position, match_domains_json, match_keywords_json,
                     match_mime_types_json, target_harness, fallback_harnesses_json,
                     timeout_secs, permission_override, created_at, updated_at
                 ) VALUES (
                     'legacy-rule', 5, '[\"code\"]', '[]',
                     '[]', 'h-v2', '[]',
                     NULL, NULL, '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z'
                 )",
                [],
            )?;
        }

        let store = Store::open(&path)?;
        assert_eq!(store.schema_version()?, 11);

        let migrated = store
            .router_rule_get("legacy-rule")?
            .ok_or("expected migrated legacy-rule")?;
        assert_eq!(migrated.origin, RuleOrigin::User);
        assert_eq!(migrated.execution_mode, ExecutionMode::AcpRoute);
        assert_eq!(migrated.position, 5);
        assert_eq!(migrated.match_domains, vec!["code".to_owned()]);

        let updated = store.router_rule_update(
            "legacy-rule",
            &RouterRuleInput {
                execution_mode: ExecutionMode::AcpRoute,
                position: 10,
                match_domains: vec!["review".to_owned()],
                match_keywords: vec![],
                match_mime_types: vec![],
                target_harness: Some("h-v2".to_owned()),
                fallback_harnesses: vec![],
                timeout_secs: None,
                permission_override: None,
            },
        )?;
        assert_eq!(updated.origin, RuleOrigin::User);
        assert_eq!(updated.position, 10);

        assert!(store.router_rule_delete("legacy-rule")?);
        assert!(store.router_rule_get("legacy-rule")?.is_none());
        Ok(())
    }

    fn create_v3_database(path: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        for index in 0..3 {
            conn.execute_batch(sql_migration(index)?)?;
        }
        conn.pragma_update(None, "user_version", 3_u32)?;
        Ok(conn)
    }

    /// Builds a v6 database by applying migrations 0..=5 (SQL scripts 0001-0004 and
    /// 0006 plus the EnsureColumn step) and setting `user_version = 6`, so that
    /// `Store::open` applies only migration 0007.
    fn create_v6_database(path: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
        let conn = create_v3_database(path)?;
        conn.execute_batch(sql_migration(3)?)?;
        ensure_column(&conn, "acp_harnesses", "model", "TEXT")?;
        conn.execute_batch(sql_migration(5)?)?;
        conn.pragma_update(None, "user_version", 6_u32)?;
        Ok(conn)
    }

    /// Builds a v7 database by applying migrations 0..=6 (all migrations except the
    /// 0008 seed) and setting `user_version = 7`, so that `Store::open` applies only
    /// migration 0008.
    fn create_v7_database(path: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
        let conn = create_v6_database(path)?;
        conn.execute_batch(sql_migration(6)?)?;
        conn.pragma_update(None, "user_version", 7_u32)?;
        Ok(conn)
    }

    /// Builds a v8 database by applying migrations 0..=7 and setting
    /// `user_version = 8`, so that `Store::open` applies only migration 0009.
    fn create_v8_database(path: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
        let conn = create_v7_database(path)?;
        conn.execute_batch(sql_migration(7)?)?;
        conn.pragma_update(None, "user_version", 8_u32)?;
        Ok(conn)
    }

    /// Builds a v9 database by applying migrations 0..=8 and setting
    /// `user_version = 9`, so that `Store::open` applies only migration 0010.
    fn create_v9_database(path: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
        let conn = create_v8_database(path)?;
        conn.execute_batch(sql_migration(8)?)?;
        conn.pragma_update(None, "user_version", 9_u32)?;
        Ok(conn)
    }

    /// Builds a v10 database by applying migrations 0..=9 and setting
    /// `user_version = 10`, so that `Store::open` applies only migration 0011.
    fn create_v10_database(path: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
        let conn = create_v9_database(path)?;
        conn.execute_batch(sql_migration(9)?)?;
        conn.pragma_update(None, "user_version", 10_u32)?;
        Ok(conn)
    }

    fn insert_v3_harness(
        conn: &Connection,
        name: &str,
        command: &str,
        args_json: &str,
        env_json: &str,
        enabled: bool,
    ) -> Result<(), rusqlite::Error> {
        conn.execute(
            "INSERT INTO acp_harnesses (
                 name, command, args_json, env_json, enabled, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z')",
            rusqlite::params![name, command, args_json, env_json, i64::from(enabled)],
        )?;
        Ok(())
    }

    #[test]
    fn migration_v3_to_v4_preserves_existing_router_configuration() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("disabled-agy.db");
        {
            let conn = create_v3_database(&path)?;
            insert_v3_harness(
                &conn,
                "agy",
                "legacy-agy",
                "[\"--legacy\"]",
                "{\"AGY_KEY\":\"secret\"}",
                false,
            )?;
            insert_v3_harness(
                &conn,
                "omp",
                "legacy-omp",
                "[\"--custom\"]",
                "{\"OMP_KEY\":\"value\"}",
                true,
            )?;
            conn.execute(
                "INSERT INTO router_rules (
                     id, origin, position, match_keywords_json, target_harness,
                     fallback_harnesses_json, created_at, updated_at
                 ) VALUES (
                     'system-ask-agent', 'system', 7, '[\"custom\"]', 'omp',
                     '[]', '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z'
                 )",
                [],
            )?;
        }

        let store = Store::open(&path)?;
        assert_eq!(store.schema_version()?, 11);
        assert_eq!(
            store.router_config_get()?.default_harness.as_deref(),
            Some("omp")
        );
        let agy = store.harness_get("agy")?.ok_or("expected agy")?;
        assert!(!agy.enabled);
        assert_eq!(agy.command, "legacy-agy");
        assert_eq!(agy.args, vec!["--legacy"]);
        assert_eq!(agy.env.get("AGY_KEY").map(String::as_str), Some("secret"));
        assert_eq!(agy.model, None);
        let omp = store.harness_get("omp")?.ok_or("expected omp")?;
        assert_eq!(omp.command, "legacy-omp");
        assert_eq!(omp.args, vec!["--custom"]);
        assert_eq!(omp.env.get("OMP_KEY").map(String::as_str), Some("value"));
        let existing_rule = store
            .router_rule_get("system-ask-agent")?
            .ok_or("expected existing rule")?;
        assert_eq!(existing_rule.origin, RuleOrigin::System);
        assert_eq!(existing_rule.position, 7);
        assert_eq!(existing_rule.match_keywords, vec!["custom"]);

        let custom_path = dir.path().join("custom-default.db");
        {
            let conn = create_v3_database(&custom_path)?;
            insert_v3_harness(&conn, "custom", "custom-command", "[]", "{}", true)?;
            conn.execute(
                "UPDATE router_config SET default_harness = 'custom' WHERE id = 1",
                [],
            )?;
        }
        let custom_store = Store::open(&custom_path)?;
        assert_eq!(
            custom_store.router_config_get()?.default_harness.as_deref(),
            Some("custom")
        );
        let seeded_rule = custom_store
            .router_rule_get("system-ask-agent")?
            .ok_or("expected seeded rule")?;
        assert_eq!(seeded_rule.target_harness.as_deref(), Some("custom"));
        assert_eq!(seeded_rule.origin, RuleOrigin::User);

        let fresh_path = dir.path().join("fresh-v3.db");
        drop(create_v3_database(&fresh_path)?);
        let fresh = Store::open(&fresh_path)?;
        assert_eq!(
            fresh.router_config_get()?.default_harness.as_deref(),
            Some("agy")
        );
        let fresh_rule = fresh
            .router_rule_get("system-ask-agent")?
            .ok_or("expected fresh rule")?;
        assert_eq!(fresh_rule.origin, RuleOrigin::User);
        assert_eq!(fresh_rule.target_harness.as_deref(), Some("agy"));
        let mut config = fresh.router_config_get()?;
        config.default_harness = Some("omp".to_owned());
        fresh.router_config_update(&RouterConfigInput {
            strategy: config.strategy,
            default_harness: config.default_harness,
            allow_conversation_reroute: config.allow_conversation_reroute,
            classifier: config.classifier,
            audit: config.audit,
        })?;
        assert!(fresh.router_rule_delete("system-ask-agent")?);
        // The 0007-seeded rows are origin = 'user' (decision D1), so they are
        // deletable; system-origin rows would return Forbidden here.
        assert!(fresh.router_rule_delete("system-mcp-clarify")?);
        assert!(fresh.router_rule_delete("system-mcp-ship")?);
        assert!(!fresh.harness_set_enabled("agy", false)?.enabled);
        Ok(())
    }

    #[test]
    fn migration_v4_without_model_adds_model_column() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("legacy-v4.db");
        {
            let conn = create_v3_database(&path)?;
            insert_v3_harness(&conn, "agy", "agy", "[\"acp\"]", "{}", true)?;
            // Simulate a pre-edit v4 schema without running the current 0004 (which now adds model); omits 0004's seeded rows (omp, default_harness, system-ask-agent) because v4->v5 is schema-only.
            conn.pragma_update(None, "user_version", 4_u32)?;
        }

        let store = Store::open(&path)?;
        assert_eq!(store.schema_version()?, 11);
        let agy = store.harness_get("agy")?.ok_or("expected agy")?;
        assert_eq!(agy.model, None);
        Ok(())
    }

    #[test]
    fn migration_v4_with_model_is_idempotent() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("current-v4.db");
        {
            let conn = create_v3_database(&path)?;
            conn.execute_batch(sql_migration(3)?)?;
            conn.execute(
                "UPDATE acp_harnesses SET model = 'gemini-4-neon-medium' WHERE name = 'agy'",
                [],
            )?;
            conn.pragma_update(None, "user_version", 4_u32)?;
        }

        let store = Store::open(&path)?;
        assert_eq!(store.schema_version()?, 11);
        let agy = store.harness_get("agy")?.ok_or("expected agy")?;
        assert_eq!(agy.model.as_deref(), Some("gemini-4-neon-medium"));
        Ok(())
    }

    #[test]
    fn migration_v5_to_v6_rebuilds_router_rules_and_seeds_mcp_memory_procedures() -> TestResult {
        use rusqlite::OptionalExtension;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("v5.db");
        {
            let conn = create_v3_database(&path)?;
            conn.execute_batch(sql_migration(3)?)?;
            ensure_column(&conn, "acp_harnesses", "model", "TEXT")?;
            conn.execute(
                "INSERT INTO router_rules (
                     id, origin, position, match_domains_json, match_keywords_json,
                     match_mime_types_json, target_harness, fallback_harnesses_json,
                     timeout_secs, permission_override, created_at, updated_at
                 ) VALUES
                     (
                         'legacy-sys', 'system', 2, '[\"ops\"]', '[\"status\"]',
                         '[]', 'agy', '[]',
                         30, 'reject', '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z'
                     ),
                     (
                         'legacy-user', 'user', 4, '[\"code\"]', '[\"fix\"]',
                         '[\"text/rust\"]', 'omp', '[\"agy\"]',
                         60, 'allow', '2025-01-02T00:00:00.000Z', '2025-01-02T00:00:00.000Z'
                     )",
                [],
            )?;
            conn.pragma_update(None, "user_version", 5_u32)?;
        }

        let store = Store::open(&path)?;
        assert_eq!(store.schema_version()?, 11);

        let sys_rule = store
            .router_rule_get("legacy-sys")?
            .ok_or("expected legacy-sys")?;
        assert_eq!(sys_rule.origin, RuleOrigin::System);
        assert_eq!(sys_rule.execution_mode, ExecutionMode::AcpRoute);
        assert_eq!(sys_rule.position, 2);
        assert_eq!(sys_rule.target_harness.as_deref(), Some("agy"));
        assert_eq!(sys_rule.match_domains, vec!["ops"]);
        assert_eq!(sys_rule.match_keywords, vec!["status"]);
        assert_eq!(sys_rule.timeout_secs, Some(30));
        assert_eq!(sys_rule.permission_override, Some(PermissionMode::Reject));

        let user_rule = store
            .router_rule_get("legacy-user")?
            .ok_or("expected legacy-user")?;
        assert_eq!(user_rule.origin, RuleOrigin::User);
        assert_eq!(user_rule.execution_mode, ExecutionMode::AcpRoute);
        assert_eq!(user_rule.position, 4);
        assert_eq!(user_rule.target_harness.as_deref(), Some("omp"));
        assert_eq!(user_rule.fallback_harnesses, vec!["agy"]);
        assert_eq!(user_rule.match_mime_types, vec!["text/rust"]);
        assert_eq!(user_rule.timeout_secs, Some(60));
        assert_eq!(user_rule.permission_override, Some(PermissionMode::Allow));

        let ask_agent = store
            .router_rule_get("system-ask-agent")?
            .ok_or("expected system-ask-agent")?;
        assert_eq!(ask_agent.origin, RuleOrigin::User);
        assert_eq!(ask_agent.execution_mode, ExecutionMode::AcpRoute);

        for (id, keyword) in [
            ("system-mcp-forget", "forget"),
            ("system-mcp-note", "note"),
            ("system-mcp-recall", "recall"),
            ("system-mcp-search", "search"),
        ] {
            let rule = store
                .router_rule_get(id)?
                .ok_or_else(|| format!("expected seeded rule {id}"))?;
            assert_eq!(rule.origin, RuleOrigin::System);
            assert_eq!(rule.execution_mode, ExecutionMode::McpDirect);
            assert_eq!(rule.position, 0);
            assert_eq!(rule.target_harness, None);
            assert!(rule.fallback_harnesses.is_empty());
            assert_eq!(rule.match_domains, vec!["memory"]);
            assert_eq!(rule.match_keywords, vec![keyword]);
        }

        store.with_conn(|conn| {
            let index_exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_router_rules_position'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            assert_eq!(index_exists, Some(1));

            let bad_mcp_target = conn.execute(
                "INSERT INTO router_rules (id, origin, execution_mode, target_harness, created_at, updated_at)
                 VALUES ('bad-1', 'system', 'mcp_direct', 'agy', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            );
            assert!(bad_mcp_target.is_err());

            let bad_mcp_fallback = conn.execute(
                "INSERT INTO router_rules (id, origin, execution_mode, target_harness, fallback_harnesses_json, created_at, updated_at)
                 VALUES ('bad-2', 'system', 'mcp_direct', NULL, '[\"agy\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            );
            assert!(bad_mcp_fallback.is_err());

            let bad_acp_null_target = conn.execute(
                "INSERT INTO router_rules (id, origin, execution_mode, target_harness, created_at, updated_at)
                 VALUES ('bad-3', 'user', 'acp_route', NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            );
            assert!(bad_acp_null_target.is_err());
            Ok(())
        })?;

        drop(store);
        let reopened = Store::open(&path)?;
        assert_eq!(reopened.schema_version()?, 11);
        let mcp_ids: Vec<String> = reopened
            .router_rule_list()?
            .into_iter()
            .filter(|r| r.execution_mode == ExecutionMode::McpDirect)
            .map(|r| r.id)
            .collect();
        assert_eq!(
            mcp_ids,
            vec![
                "system-mcp-forget",
                "system-mcp-note",
                "system-mcp-recall",
                "system-mcp-search",
            ]
        );
        Ok(())
    }

    #[test]
    fn migration_v6_to_v7_seeds_clarify_and_ship_acp_route_rules() -> TestResult {
        // (a) Fresh database: both rows are seeded with the exact expected values.
        let fresh = Store::open_in_memory()?;
        assert_eq!(fresh.schema_version()?, 11);
        for (id, keyword) in [
            ("system-mcp-clarify", "clarify"),
            ("system-mcp-ship", "ship"),
        ] {
            let rule = fresh
                .router_rule_get(id)?
                .ok_or_else(|| format!("expected seeded rule {id}"))?;
            assert_eq!(rule.origin, RuleOrigin::User);
            assert_eq!(rule.execution_mode, ExecutionMode::AcpRoute);
            assert_eq!(rule.position, 0);
            assert_eq!(rule.target_harness.as_deref(), Some("agy"));
            assert!(rule.match_domains.is_empty());
            assert_eq!(rule.match_keywords, vec![keyword]);
            assert!(rule.match_mime_types.is_empty());
            assert!(rule.fallback_harnesses.is_empty());
            assert_eq!(rule.timeout_secs, None);
            assert_eq!(rule.permission_override, None);
        }

        // (d) Idempotency: executing the 0007 script a second time leaves exactly
        // the two rows (INSERT OR IGNORE) and adds no other rows.
        let script = sql_migration(6)?;
        fresh.with_conn(|conn| {
            conn.execute_batch(script)?;
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM router_rules WHERE id IN ('system-mcp-clarify', 'system-mcp-ship')",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 2);
            Ok(())
        })?;
        assert_eq!(fresh.router_rule_list()?.len(), 7);

        let dir = tempfile::tempdir()?;

        // (b) Upgrade path: a v6 database gets only migration 0007 applied; the
        // pre-existing rows are untouched.
        let path = dir.path().join("v6.db");
        {
            let conn = create_v6_database(&path)?;
            let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(version, 6);
        }
        let upgraded = Store::open(&path)?;
        assert_eq!(upgraded.schema_version()?, 11);
        let ids: Vec<String> = upgraded
            .router_rule_list()?
            .into_iter()
            .map(|rule| rule.id)
            .collect();
        assert_eq!(
            ids,
            vec![
                "system-ask-agent",
                "system-mcp-clarify",
                "system-mcp-forget",
                "system-mcp-note",
                "system-mcp-recall",
                "system-mcp-search",
                "system-mcp-ship",
            ]
        );
        let clarify = upgraded
            .router_rule_get("system-mcp-clarify")?
            .ok_or("expected system-mcp-clarify")?;
        assert_eq!(clarify.origin, RuleOrigin::User);
        assert_eq!(clarify.execution_mode, ExecutionMode::AcpRoute);
        assert_eq!(clarify.target_harness.as_deref(), Some("agy"));
        let ask_agent = upgraded
            .router_rule_get("system-ask-agent")?
            .ok_or("expected system-ask-agent")?;
        assert_eq!(ask_agent.origin, RuleOrigin::User);
        assert_eq!(ask_agent.target_harness.as_deref(), Some("agy"));

        // (c) Guard semantics: a v6 database with default_harness = NULL gets no
        // new rows, while the pre-existing rows remain.
        let guard_path = dir.path().join("v6-null-default.db");
        {
            let conn = create_v6_database(&guard_path)?;
            conn.execute(
                "UPDATE router_config SET default_harness = NULL WHERE id = 1",
                [],
            )?;
        }
        let guarded = Store::open(&guard_path)?;
        assert_eq!(guarded.schema_version()?, 11);
        assert!(guarded.router_rule_get("system-mcp-clarify")?.is_none());
        assert!(guarded.router_rule_get("system-mcp-ship")?.is_none());
        assert!(guarded.router_rule_get("system-ask-agent")?.is_some());
        Ok(())
    }

    #[test]
    fn migration_v7_to_v8_seeds_vibe_harness() -> TestResult {
        // (a) Fresh database: the 0008 seed row is present with the placeholder
        // VIBE_HOME env, and the router default harness stays `agy`.
        let fresh = Store::open_in_memory()?;
        assert_eq!(fresh.schema_version()?, 11);
        let vibe = fresh
            .harness_get("vibe")?
            .ok_or("expected seeded vibe harness")?;
        assert_eq!(vibe.command, "vibe-acp");
        assert!(vibe.args.is_empty());
        assert_eq!(
            vibe.env,
            BTreeMap::from([(
                "VIBE_HOME".to_owned(),
                "__VIBE_HOME_PENDING_INIT__".to_owned()
            )])
        );
        assert!(!vibe.enabled);
        assert_eq!(
            fresh.router_config_get()?.default_harness.as_deref(),
            Some("agy")
        );

        // (b) Idempotency: customizing vibe and re-executing 0008 leaves
        // exactly one row with every customized field intact.
        let mut custom_input = HarnessInput {
            command: "custom-vibe".to_owned(),
            args: vec!["--flag".to_owned()],
            env: BTreeMap::from([("VIBE_HOME".to_owned(), "/custom/vibe".to_owned())]),
            model: Some("custom-model".to_owned()),
            enabled: true,
            workdir: None,
            turn_timeout_secs: None,
            turn_idle_timeout_secs: None,
            permission_default: None,
            capabilities: HarnessCapabilities::default(),
            health_check: HarnessHealthCheck::default(),
        };
        fresh.harness_update("vibe", &custom_input)?;
        let script = sql_migration(7)?;
        fresh.with_conn(|conn| {
            conn.execute_batch(script)?;
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM acp_harnesses WHERE name = 'vibe'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1);
            Ok(())
        })?;
        let after_rerun = fresh
            .harness_get("vibe")?
            .ok_or("expected vibe row after re-run")?;
        assert_eq!(after_rerun.command, "custom-vibe");
        assert_eq!(after_rerun.args, vec!["--flag".to_owned()]);
        assert_eq!(
            after_rerun.env.get("VIBE_HOME").map(String::as_str),
            Some("/custom/vibe")
        );
        assert_eq!(after_rerun.model.as_deref(), Some("custom-model"));
        assert!(after_rerun.enabled);

        // (c) Upgrade path: a v7 database gains exactly the vibe row when opened;
        // the pre-existing sentinel harness row is untouched.
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("v7.db");
        {
            let conn = create_v7_database(&path)?;
            let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(version, 7);
            insert_v3_harness(&conn, "sentinel", "sentinel-cmd", "[]", "{}", true)?;
        }
        let upgraded = Store::open(&path)?;
        assert_eq!(upgraded.schema_version()?, 11);
        let sentinel = upgraded
            .harness_get("sentinel")?
            .ok_or("expected sentinel harness")?;
        assert_eq!(sentinel.command, "sentinel-cmd");
        assert!(sentinel.enabled);
        let vibe = upgraded
            .harness_get("vibe")?
            .ok_or("expected seeded vibe harness")?;
        assert_eq!(vibe.command, "vibe-acp");
        assert!(vibe.args.is_empty());
        assert_eq!(
            vibe.env.get("VIBE_HOME").map(String::as_str),
            Some("__VIBE_HOME_PENDING_INIT__")
        );
        assert!(!vibe.enabled);

        // (d) Upgrade path with a pre-existing customized vibe row: all fields
        // survive v7 -> v8 unchanged.
        let custom_path = dir.path().join("v7-custom-vibe.db");
        {
            let conn = create_v7_database(&custom_path)?;
            insert_v3_harness(
                &conn,
                "vibe",
                "my-vibe",
                "[\"--custom\"]",
                "{\"VIBE_HOME\":\"/opt/vibe\"}",
                true,
            )?;
        }
        custom_input.args = vec!["--custom".to_owned()];
        let upgraded_custom = Store::open(&custom_path)?;
        assert_eq!(upgraded_custom.schema_version()?, 11);
        let preserved = upgraded_custom
            .harness_get("vibe")?
            .ok_or("expected preserved vibe harness")?;
        assert_eq!(preserved.command, "my-vibe");
        assert_eq!(preserved.args, custom_input.args);
        assert_eq!(
            preserved.env.get("VIBE_HOME").map(String::as_str),
            Some("/opt/vibe")
        );
        assert!(preserved.enabled);
        Ok(())
    }

    #[test]
    fn migration_v8_to_v9_creates_and_seeds_task_types() -> TestResult {
        // (a) Fresh database: seeded ask, clarify, ship rows exist at schema v9.
        let fresh = Store::open_in_memory()?;
        assert_eq!(fresh.schema_version()?, 11);
        let seeded: Vec<String> = fresh
            .task_type_list()?
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(seeded, vec!["ask", "clarify", "ship"]);

        // (b) Idempotency: customizing a seeded row and re-running 0009 leaves it intact.
        fresh.task_type_update(
            "ask",
            &TaskTypeInput {
                acp_command: None,
                description: "Custom ask description.".to_owned(),
                ttl_secs: Some(60),
                enabled: false,
            },
        )?;
        let script = sql_migration(8)?;
        fresh.with_conn(|conn| {
            conn.execute_batch(script)?;
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM task_types", [], |row| row.get(0))?;
            assert_eq!(count, 3);
            Ok(())
        })?;
        let ask = fresh.task_type_get("ask")?.ok_or("expected ask row")?;
        assert_eq!(ask.description, "Custom ask description.");
        assert_eq!(ask.ttl_secs, Some(60));
        assert!(!ask.enabled);

        // (c) Upgrade path: v8 -> v9 creates and seeds task_types without disturbing existing rows.
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("v8.db");
        {
            let conn = create_v8_database(&path)?;
            let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(version, 8);
            insert_v3_harness(&conn, "sentinel", "sentinel-cmd", "[]", "{}", true)?;
        }
        let upgraded = Store::open(&path)?;
        assert_eq!(upgraded.schema_version()?, 11);
        assert!(upgraded.harness_get("sentinel")?.is_some());
        let upgraded_names: Vec<String> = upgraded
            .task_type_list()?
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(upgraded_names, vec!["ask", "clarify", "ship"]);

        // (d) SQLite CHECK constraints reject invalid rows even when bypassing Rust validation.
        upgraded.with_conn(|conn| {
            let bad_inserts = [
                "INSERT INTO task_types (name, acp_command, description, ttl_secs, enabled, created_at, updated_at)
                 VALUES ('', NULL, 'desc', NULL, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                "INSERT INTO task_types (name, acp_command, description, ttl_secs, enabled, created_at, updated_at)
                 VALUES ('bad1', 'no-slash', 'desc', NULL, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                "INSERT INTO task_types (name, acp_command, description, ttl_secs, enabled, created_at, updated_at)
                 VALUES ('bad2', '/line' || char(10) || 'break', 'desc', NULL, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                "INSERT INTO task_types (name, acp_command, description, ttl_secs, enabled, created_at, updated_at)
                 VALUES ('bad3', '/cr' || char(13) || 'break', 'desc', NULL, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                "INSERT INTO task_types (name, acp_command, description, ttl_secs, enabled, created_at, updated_at)
                 VALUES ('bad4', NULL, '   ', NULL, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                "INSERT INTO task_types (name, acp_command, description, ttl_secs, enabled, created_at, updated_at)
                 VALUES ('bad5', NULL, 'desc', 0, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                "INSERT INTO task_types (name, acp_command, description, ttl_secs, enabled, created_at, updated_at)
                 VALUES ('bad6', NULL, 'desc', NULL, 2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            ];
            for sql in bad_inserts {
                assert!(conn.execute(sql, []).is_err(), "expected CHECK error for: {sql}");
            }
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn migration_v9_to_v10_creates_oauth_tables_preserving_existing_rows() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("v9.db");
        {
            let conn = create_v9_database(&path)?;
            let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(version, 9);
            insert_v3_harness(&conn, "sentinel", "sentinel-cmd", "[]", "{}", true)?;
            conn.execute(
                "INSERT INTO api_tokens (name, token_hash, created_at) \
                 VALUES ('sentinel', 'deadbeef', '2025-01-01T00:00:00.000Z')",
                [],
            )?;
        }

        let store = Store::open(&path)?;
        assert_eq!(store.schema_version()?, 11);
        // Pre-existing rows survive the v9 -> v10 upgrade.
        assert!(store.harness_get("sentinel")?.is_some());
        assert_eq!(store.token_list()?.len(), 1);
        // The OAuth tables exist and are usable on the upgraded database.
        let client = store.oauth_client_insert(&OAuthClientInput {
            client_id: "client-1".to_owned(),
            name: "Upgraded client".to_owned(),
            redirect_uris: vec!["https://client.example/cb".to_owned()],
            token_endpoint_auth_method: "none".to_owned(),
        })?;
        assert_eq!(client.client_id, "client-1");
        assert_eq!(store.oauth_client_get("client-1")?, Some(client));
        Ok(())
    }

    /// One `PRAGMA table_info(acp_harnesses)` row: (name, type, notnull, default, pk).
    type TableInfoRow = (String, String, i64, Option<String>, i64);

    /// Returns the `PRAGMA table_info(acp_harnesses)` rows of `store` for schema
    /// comparison between databases.
    fn harness_table_info(store: &Store) -> Result<Vec<TableInfoRow>, StoreError> {
        store.with_conn(|conn| {
            let mut statement = conn.prepare("PRAGMA table_info(acp_harnesses)")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })?;
            let info = rows.collect::<Result<Vec<_>, _>>()?;
            Ok(info)
        })
    }

    #[test]
    fn migration_v10_to_v11_adds_turn_idle_timeout_column() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("v10.db");
        {
            let conn = create_v10_database(&path)?;
            let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(version, 10);
            insert_v3_harness(&conn, "sentinel", "sentinel-cmd", "[]", "{}", true)?;
        }

        // Upgrade path: a v10 database gains the new column; the pre-existing
        // harness row survives with a NULL (unset) idle override.
        let upgraded = Store::open(&path)?;
        assert_eq!(upgraded.schema_version()?, 11);
        let sentinel = upgraded
            .harness_get("sentinel")?
            .ok_or("expected sentinel harness")?;
        assert_eq!(sentinel.command, "sentinel-cmd");
        assert!(sentinel.enabled);
        assert_eq!(sentinel.turn_timeout_secs, None);
        assert_eq!(sentinel.turn_idle_timeout_secs, None);

        // The new column is writable and readable on the upgraded database.
        let input = HarnessInput {
            command: "sentinel-cmd".to_owned(),
            args: vec![],
            env: BTreeMap::new(),
            model: None,
            enabled: true,
            workdir: None,
            turn_timeout_secs: Some(120),
            turn_idle_timeout_secs: Some(45),
            permission_default: None,
            capabilities: HarnessCapabilities::default(),
            health_check: HarnessHealthCheck::default(),
        };
        let updated = upgraded.harness_update("sentinel", &input)?;
        assert_eq!(updated.turn_timeout_secs, Some(120));
        assert_eq!(updated.turn_idle_timeout_secs, Some(45));
        let fetched = upgraded
            .harness_get("sentinel")?
            .ok_or("expected sentinel harness")?;
        assert_eq!(fetched.turn_idle_timeout_secs, Some(45));

        // The SQLite CHECK constraint rejects non-positive values even when
        // bypassing Rust validation.
        upgraded.with_conn(|conn| {
            let bad = conn.execute(
                "INSERT INTO acp_harnesses (name, command, turn_idle_timeout_secs, created_at, updated_at)
                 VALUES ('bad-idle', 'cmd', 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            );
            assert!(bad.is_err());
            Ok(())
        })?;

        // Fresh and upgraded databases reach the same schema.
        let fresh = Store::open_in_memory()?;
        assert_eq!(fresh.schema_version()?, 11);
        assert_eq!(harness_table_info(&upgraded)?, harness_table_info(&fresh)?);
        Ok(())
    }

    #[test]
    fn random_hex_is_lowercase_hex() -> TestResult {
        let value = random_hex(16)?;
        assert_eq!(value.len(), 32);
        assert!(value.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        Ok(())
    }

    #[test]
    fn hash_secret_is_sha256_hex() {
        assert_eq!(
            hash_secret("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
