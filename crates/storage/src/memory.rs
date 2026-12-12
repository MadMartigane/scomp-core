use rusqlite::{OptionalExtension, Row, params};

use crate::{Store, StoreError};

const MEMORY_COLUMNS: &str = "sector_id, key, content, created_at, updated_at";

/// One key/value memory entry of a sector.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MemoryEntry {
    pub sector_id: String,
    pub key: String,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
}

impl MemoryEntry {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            sector_id: row.get(0)?,
            key: row.get(1)?,
            content: row.get(2)?,
            created_at: row.get(3)?,
            updated_at: row.get(4)?,
        })
    }
}

impl Store {
    pub fn memory_get(&self, sector: &str, key: &str) -> Result<Option<MemoryEntry>, StoreError> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    &format!(
                        "SELECT {MEMORY_COLUMNS} FROM memory WHERE sector_id = ?1 AND key = ?2"
                    ),
                    params![sector, key],
                    MemoryEntry::from_row,
                )
                .optional()?)
        })
    }

    /// Inserts or updates an entry; the creation date of an existing entry is kept.
    pub fn memory_set(
        &self,
        sector: &str,
        key: &str,
        content: &str,
    ) -> Result<MemoryEntry, StoreError> {
        self.with_conn(|conn| {
            Ok(conn.query_row(
                &format!(
                    "INSERT INTO memory (sector_id, key, content, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'), \
                             strftime('%Y-%m-%dT%H:%M:%fZ','now')) \
                     ON CONFLICT(sector_id, key) DO UPDATE SET \
                         content = excluded.content, updated_at = excluded.updated_at \
                     RETURNING {MEMORY_COLUMNS}"
                ),
                params![sector, key, content],
                MemoryEntry::from_row,
            )?)
        })
    }

    /// Lists a sector ordered by key; `prefix` is matched literally.
    pub fn memory_list(
        &self,
        sector: &str,
        prefix: Option<&str>,
    ) -> Result<Vec<MemoryEntry>, StoreError> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {MEMORY_COLUMNS} FROM memory \
                 WHERE sector_id = ?1 AND (?2 IS NULL OR substr(key, 1, length(?2)) = ?2) \
                 ORDER BY key"
            ))?;
            let entries = statement
                .query_map(params![sector, prefix], MemoryEntry::from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(entries)
        })
    }

    /// Returns `true` when an entry was deleted.
    pub fn memory_delete(&self, sector: &str, key: &str) -> Result<bool, StoreError> {
        self.with_conn(|conn| {
            let deleted = conn.execute(
                "DELETE FROM memory WHERE sector_id = ?1 AND key = ?2",
                params![sector, key],
            )?;
            Ok(deleted > 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GLOBAL_SECTOR;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn set_twice_keeps_created_at_and_changes_content() -> TestResult {
        let store = Store::open_in_memory()?;
        let first = store.memory_set(GLOBAL_SECTOR, "color", "blue")?;
        let second = store.memory_set(GLOBAL_SECTOR, "color", "red")?;
        assert_eq!(second.created_at, first.created_at);
        assert_eq!(second.content, "red");
        assert_eq!(store.memory_get(GLOBAL_SECTOR, "color")?, Some(second));
        Ok(())
    }

    #[test]
    fn list_prefix_is_literal() -> TestResult {
        let store = Store::open_in_memory()?;
        for key in ["a%x", "abc", "a_", "b"] {
            store.memory_set(GLOBAL_SECTOR, key, "v")?;
        }
        let keys: Vec<String> = store
            .memory_list(GLOBAL_SECTOR, Some("a%"))?
            .into_iter()
            .map(|entry| entry.key)
            .collect();
        assert_eq!(keys, ["a%x"]);
        assert_eq!(store.memory_list(GLOBAL_SECTOR, None)?.len(), 4);
        Ok(())
    }

    #[test]
    fn sectors_are_isolated() -> TestResult {
        let store = Store::open_in_memory()?;
        store.memory_set(GLOBAL_SECTOR, "k", "global")?;
        store.memory_set("other", "k", "other")?;
        assert_eq!(
            store.memory_get("other", "k")?.map(|entry| entry.content),
            Some("other".to_owned())
        );
        assert!(store.memory_delete(GLOBAL_SECTOR, "k")?);
        assert!(!store.memory_delete(GLOBAL_SECTOR, "k")?);
        assert!(store.memory_get("other", "k")?.is_some());
        Ok(())
    }
}
