use rusqlite::{OptionalExtension, Row, params};

use crate::{Store, StoreError};

const CONVERSATION_COLUMNS: &str = "conversation_id, harness, session_id, created_at, updated_at";

/// Maps a Scomp conversation id to the ACP session of the harness that owns it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Conversation {
    pub conversation_id: String,
    pub harness: String,
    pub session_id: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Conversation {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            conversation_id: row.get(0)?,
            harness: row.get(1)?,
            session_id: row.get(2)?,
            created_at: row.get(3)?,
            updated_at: row.get(4)?,
        })
    }
}

impl Store {
    pub fn conversation_get(
        &self,
        conversation_id: &str,
    ) -> Result<Option<Conversation>, StoreError> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    &format!(
                        "SELECT {CONVERSATION_COLUMNS} FROM conversations WHERE conversation_id = ?1"
                    ),
                    params![conversation_id],
                    Conversation::from_row,
                )
                .optional()?)
        })
    }

    pub fn conversation_insert(
        &self,
        conversation_id: &str,
        harness: &str,
        session_id: &str,
    ) -> Result<Conversation, StoreError> {
        self.with_conn(|conn| {
            Ok(conn.query_row(
                &format!(
                    "INSERT INTO conversations \
                         (conversation_id, harness, session_id, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'), \
                             strftime('%Y-%m-%dT%H:%M:%fZ','now')) \
                     RETURNING {CONVERSATION_COLUMNS}"
                ),
                params![conversation_id, harness, session_id],
                Conversation::from_row,
            )?)
        })
    }

    pub fn conversation_touch(&self, conversation_id: &str) -> Result<(), StoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE conversations SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                 WHERE conversation_id = ?1",
                params![conversation_id],
            )?;
            Ok(())
        })
    }

    /// Lists conversations, most recently updated first.
    pub fn conversation_list(&self) -> Result<Vec<Conversation>, StoreError> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {CONVERSATION_COLUMNS} FROM conversations ORDER BY updated_at DESC"
            ))?;
            let conversations = statement
                .query_map([], Conversation::from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(conversations)
        })
    }

    /// Deletes a conversation routing row, returning `true` when a row was removed.
    pub fn conversation_delete(&self, conversation_id: &str) -> Result<bool, StoreError> {
        self.with_conn(|conn| {
            let deleted = conn.execute(
                "DELETE FROM conversations WHERE conversation_id = ?1",
                params![conversation_id],
            )?;
            Ok(deleted > 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn insert_get_touch_and_list() -> TestResult {
        let store = Store::open_in_memory()?;
        let inserted = store.conversation_insert("c1", "omp", "session-1")?;
        assert_eq!(store.conversation_get("c1")?, Some(inserted));
        assert_eq!(store.conversation_get("missing")?, None);
        store.conversation_touch("c1")?;
        assert_eq!(store.conversation_list()?.len(), 1);
        assert!(store.conversation_delete("c1")?);
        assert!(!store.conversation_delete("c1")?);
        assert_eq!(store.conversation_get("c1")?, None);
        Ok(())
    }
}
