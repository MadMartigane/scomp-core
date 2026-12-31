use rusqlite::{OptionalExtension, Row, params};

use crate::{Store, StoreError};

const TASK_TYPE_COLUMNS: &str =
    "name, acp_command, description, ttl_secs, enabled, created_at, updated_at";

const MAX_NAME_BYTES: usize = 64;
const MAX_ACP_COMMAND_CHARS: usize = 128;
const MAX_DESCRIPTION_CHARS: usize = 512;

/// Stored custom async task type definition.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskTypeRecord {
    pub name: String,
    pub acp_command: Option<String>,
    pub description: String,
    pub ttl_secs: Option<u64>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Input payload for creating or updating a task type definition.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskTypeInput {
    pub acp_command: Option<String>,
    pub description: String,
    pub ttl_secs: Option<u64>,
    pub enabled: bool,
}

struct ValidatedInput {
    acp_command: Option<String>,
    description: String,
    ttl_secs: Option<i64>,
    enabled: i64,
}

fn from_sqlite_bool(value: i64, field: &str) -> Result<bool, StoreError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(StoreError::InvalidData(format!(
            "{field} must be 0 or 1, got {value}"
        ))),
    }
}

fn from_sqlite_u64(value: i64, field: &str) -> Result<u64, StoreError> {
    u64::try_from(value)
        .map_err(|_| StoreError::InvalidData(format!("{field} must be non-negative")))
}

fn map_insert_error(err: rusqlite::Error, conflict_msg: String) -> StoreError {
    if let rusqlite::Error::SqliteFailure(ffi_err, _) = &err
        && ffi_err.code == rusqlite::ErrorCode::ConstraintViolation
        && matches!(
            ffi_err.extended_code.get(),
            rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY | rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
        )
    {
        return StoreError::Conflict(conflict_msg);
    }
    StoreError::Sqlite(err)
}

fn collect_rows<T>(
    rows: impl Iterator<Item = rusqlite::Result<Result<T, StoreError>>>,
) -> Result<Vec<T>, StoreError> {
    let mut out = Vec::new();
    for row in rows {
        out.push(row??);
    }
    Ok(out)
}

fn validate_task_type_name(raw: &str) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_NAME_BYTES {
        return Err(StoreError::InvalidInput(format!(
            "task type name must be 1..={MAX_NAME_BYTES} ASCII bytes"
        )));
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(StoreError::InvalidInput(
            "task type name must match ^[a-z0-9][a-z0-9_-]*$".to_owned(),
        ));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err(StoreError::InvalidInput(
            "task type name must match ^[a-z0-9][a-z0-9_-]*$".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_acp_command(raw: Option<&str>) -> Result<Option<String>, StoreError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.starts_with('/') {
        return Err(StoreError::InvalidInput(
            "acp_command must start with '/'".to_owned(),
        ));
    }
    let char_count = trimmed.chars().count();
    if char_count <= 1 {
        return Err(StoreError::InvalidInput(
            "acp_command must not be a bare '/'".to_owned(),
        ));
    }
    if char_count > MAX_ACP_COMMAND_CHARS {
        return Err(StoreError::InvalidInput(format!(
            "acp_command must be at most {MAX_ACP_COMMAND_CHARS} characters"
        )));
    }
    if trimmed
        .chars()
        .any(|c| c == '\n' || c == '\r' || c == '\0' || c.is_whitespace())
    {
        return Err(StoreError::InvalidInput(
            "acp_command must not contain whitespace or control characters".to_owned(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn validate_description(raw: &str) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidInput(
            "description must not be empty".to_owned(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(StoreError::InvalidInput(
            "description must not contain NUL bytes".to_owned(),
        ));
    }
    if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(StoreError::InvalidInput(format!(
            "description must be at most {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_ttl_secs(ttl: Option<u64>) -> Result<Option<i64>, StoreError> {
    let Some(value) = ttl else {
        return Ok(None);
    };
    if value == 0 {
        return Err(StoreError::InvalidInput(
            "ttl_secs must be at least 1".to_owned(),
        ));
    }
    i64::try_from(value)
        .map(Some)
        .map_err(|_| StoreError::InvalidInput("ttl_secs exceeds SQLite integer range".to_owned()))
}

fn validate_input(input: &TaskTypeInput) -> Result<ValidatedInput, StoreError> {
    Ok(ValidatedInput {
        acp_command: validate_acp_command(input.acp_command.as_deref())?,
        description: validate_description(&input.description)?,
        ttl_secs: validate_ttl_secs(input.ttl_secs)?,
        enabled: i64::from(input.enabled),
    })
}

impl TaskTypeRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Result<Self, StoreError>> {
        let name: String = row.get(0)?;
        let acp_command: Option<String> = row.get(1)?;
        let description: String = row.get(2)?;
        let ttl_raw: Option<i64> = row.get(3)?;
        let enabled_raw: i64 = row.get(4)?;
        let created_at: String = row.get(5)?;
        let updated_at: String = row.get(6)?;

        Ok((|| {
            let ttl_secs = ttl_raw
                .map(|v| from_sqlite_u64(v, "ttl_secs"))
                .transpose()?;
            let enabled = from_sqlite_bool(enabled_raw, "enabled")?;
            Ok(Self {
                name,
                acp_command,
                description,
                ttl_secs,
                enabled,
                created_at,
                updated_at,
            })
        })())
    }
}

impl Store {
    /// Lists all task types ordered by name ascending.
    pub fn task_type_list(&self) -> Result<Vec<TaskTypeRecord>, StoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {TASK_TYPE_COLUMNS} FROM task_types ORDER BY name ASC"
            ))?;
            let rows = stmt.query_map([], TaskTypeRecord::from_row)?;
            collect_rows(rows)
        })
    }

    /// Lists only enabled task types ordered by name ascending.
    pub fn task_type_list_enabled(&self) -> Result<Vec<TaskTypeRecord>, StoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {TASK_TYPE_COLUMNS} FROM task_types WHERE enabled = 1 ORDER BY name ASC"
            ))?;
            let rows = stmt.query_map([], TaskTypeRecord::from_row)?;
            collect_rows(rows)
        })
    }

    /// Returns a single task type by name, if present.
    pub fn task_type_get(&self, name: &str) -> Result<Option<TaskTypeRecord>, StoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!("SELECT {TASK_TYPE_COLUMNS} FROM task_types WHERE name = ?1"),
                    params![name],
                    TaskTypeRecord::from_row,
                )
                .optional()?;
            row.transpose()
        })
    }

    /// Creates a new task type definition.
    pub fn task_type_create(
        &self,
        name: &str,
        input: &TaskTypeInput,
    ) -> Result<TaskTypeRecord, StoreError> {
        let valid_name = validate_task_type_name(name)?;
        let valid = validate_input(input)?;
        self.with_conn(|conn| {
            let result = conn.query_row(
                &format!(
                    "INSERT INTO task_types (
                         name, acp_command, description, ttl_secs, enabled, created_at, updated_at
                     ) VALUES (
                         ?1, ?2, ?3, ?4, ?5,
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                     )
                     RETURNING {TASK_TYPE_COLUMNS}"
                ),
                params![
                    valid_name,
                    valid.acp_command,
                    valid.description,
                    valid.ttl_secs,
                    valid.enabled,
                ],
                TaskTypeRecord::from_row,
            );
            match result {
                Ok(record) => record,
                Err(err) => Err(map_insert_error(
                    err,
                    format!("task type '{valid_name}' already exists"),
                )),
            }
        })
    }

    /// Updates an existing task type definition.
    pub fn task_type_update(
        &self,
        name: &str,
        input: &TaskTypeInput,
    ) -> Result<TaskTypeRecord, StoreError> {
        let valid = validate_input(input)?;
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!(
                        "UPDATE task_types SET
                             acp_command = ?2,
                             description = ?3,
                             ttl_secs = ?4,
                             enabled = ?5,
                             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                         WHERE name = ?1
                         RETURNING {TASK_TYPE_COLUMNS}"
                    ),
                    params![
                        name,
                        valid.acp_command,
                        valid.description,
                        valid.ttl_secs,
                        valid.enabled,
                    ],
                    TaskTypeRecord::from_row,
                )
                .optional()?;
            match row {
                Some(record) => record,
                None => Err(StoreError::NotFound(format!(
                    "task type '{name}' not found"
                ))),
            }
        })
    }

    /// Enables or disables an existing task type definition.
    pub fn task_type_set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<TaskTypeRecord, StoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!(
                        "UPDATE task_types SET
                             enabled = ?2,
                             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                         WHERE name = ?1
                         RETURNING {TASK_TYPE_COLUMNS}"
                    ),
                    params![name, i64::from(enabled)],
                    TaskTypeRecord::from_row,
                )
                .optional()?;
            match row {
                Some(record) => record,
                None => Err(StoreError::NotFound(format!(
                    "task type '{name}' not found"
                ))),
            }
        })
    }

    /// Deletes a task type definition, returning `true` when a row was removed.
    pub fn task_type_delete(&self, name: &str) -> Result<bool, StoreError> {
        self.with_conn(|conn| {
            let deleted = conn.execute("DELETE FROM task_types WHERE name = ?1", params![name])?;
            Ok(deleted > 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn seeded_task_types_are_listed() -> TestResult {
        let store = Store::open_in_memory()?;
        let items = store.task_type_list()?;
        let names: Vec<&str> = items.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["ask", "clarify", "ship"]);
        assert_eq!(items[0].acp_command, None);
        assert_eq!(items[1].acp_command.as_deref(), Some("/clarify"));
        assert_eq!(items[2].acp_command.as_deref(), Some("/ship"));
        assert!(items.iter().all(|t| t.enabled && t.ttl_secs.is_none()));
        Ok(())
    }

    #[test]
    fn crud_lifecycle_and_enabled_filtering() -> TestResult {
        let store = Store::open_in_memory()?;
        let created = store.task_type_create(
            "  review  ",
            &TaskTypeInput {
                acp_command: Some("  /review  ".to_owned()),
                description: "  Run a code review.  ".to_owned(),
                ttl_secs: Some(120),
                enabled: true,
            },
        )?;
        assert_eq!(created.name, "review");
        assert_eq!(created.acp_command.as_deref(), Some("/review"));
        assert_eq!(created.description, "Run a code review.");
        assert_eq!(created.ttl_secs, Some(120));
        assert!(created.enabled);

        assert_eq!(store.task_type_get("review")?, Some(created.clone()));

        let dup = store.task_type_create(
            "review",
            &TaskTypeInput {
                acp_command: None,
                description: "Duplicate.".to_owned(),
                ttl_secs: None,
                enabled: true,
            },
        );
        assert!(matches!(dup, Err(StoreError::Conflict(_))));

        let updated = store.task_type_update(
            "review",
            &TaskTypeInput {
                acp_command: Some("   ".to_owned()),
                description: "Updated review.".to_owned(),
                ttl_secs: None,
                enabled: true,
            },
        )?;
        assert_eq!(updated.acp_command, None);
        assert_eq!(updated.description, "Updated review.");
        assert_eq!(updated.ttl_secs, None);

        let disabled = store.task_type_set_enabled("review", false)?;
        assert!(!disabled.enabled);
        let enabled_names: Vec<String> = store
            .task_type_list_enabled()?
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(enabled_names, vec!["ask", "clarify", "ship"]);
        assert_eq!(store.task_type_list()?.len(), 4);

        let re_enabled = store.task_type_set_enabled("review", true)?;
        assert!(re_enabled.enabled);
        assert_eq!(store.task_type_list_enabled()?.len(), 4);

        assert!(store.task_type_delete("review")?);
        assert!(!store.task_type_delete("review")?);
        assert!(store.task_type_get("review")?.is_none());

        let missing_update = store.task_type_update(
            "missing",
            &TaskTypeInput {
                acp_command: None,
                description: "Valid.".to_owned(),
                ttl_secs: None,
                enabled: true,
            },
        );
        assert!(matches!(missing_update, Err(StoreError::NotFound(_))));
        assert!(matches!(
            store.task_type_set_enabled("missing", false),
            Err(StoreError::NotFound(_))
        ));
        Ok(())
    }

    #[test]
    fn validation_rejects_malformed_inputs() {
        assert_eq!(validate_task_type_name("a").unwrap(), "a");
        assert_eq!(validate_task_type_name("0-a_b").unwrap(), "0-a_b");
        assert!(validate_task_type_name("").is_err());
        assert!(validate_task_type_name("   ").is_err());
        assert!(validate_task_type_name("Review").is_err());
        assert!(validate_task_type_name("-review").is_err());
        assert!(validate_task_type_name("_review").is_err());
        assert!(validate_task_type_name("bad name").is_err());
        assert!(validate_task_type_name("bad/name").is_err());
        let max_name = "a".repeat(MAX_NAME_BYTES);
        assert!(validate_task_type_name(&max_name).is_ok());
        assert!(validate_task_type_name(&"a".repeat(MAX_NAME_BYTES + 1)).is_err());

        assert_eq!(validate_acp_command(None).unwrap(), None);
        assert_eq!(validate_acp_command(Some("   ")).unwrap(), None);
        assert_eq!(
            validate_acp_command(Some(" /review ")).unwrap().as_deref(),
            Some("/review")
        );
        assert!(validate_acp_command(Some("review")).is_err());
        assert!(validate_acp_command(Some("/")).is_err());
        assert!(validate_acp_command(Some("/rev iew")).is_err());
        assert!(validate_acp_command(Some("/rev\niew")).is_err());
        assert!(validate_acp_command(Some("/rev\riew")).is_err());
        assert!(validate_acp_command(Some("/rev\0iew")).is_err());
        let max_cmd = format!("/{}", "a".repeat(MAX_ACP_COMMAND_CHARS - 1));
        assert!(validate_acp_command(Some(&max_cmd)).is_ok());
        let too_long_cmd = format!("/{}", "a".repeat(MAX_ACP_COMMAND_CHARS));
        assert!(validate_acp_command(Some(&too_long_cmd)).is_err());

        assert_eq!(validate_description("  ok  ").unwrap(), "ok");
        assert!(validate_description("").is_err());
        assert!(validate_description("   ").is_err());
        assert!(validate_description("bad\0desc").is_err());
        let max_desc = "x".repeat(MAX_DESCRIPTION_CHARS);
        assert!(validate_description(&max_desc).is_ok());
        assert!(validate_description(&"x".repeat(MAX_DESCRIPTION_CHARS + 1)).is_err());

        assert_eq!(validate_ttl_secs(None).unwrap(), None);
        assert_eq!(validate_ttl_secs(Some(1)).unwrap(), Some(1));
        assert!(validate_ttl_secs(Some(0)).is_err());
        assert!(validate_ttl_secs(Some(u64::MAX)).is_err());
    }
}
