use rusqlite::{OptionalExtension, Row, params};

use crate::{Store, StoreError, hash_secret, random_hex};

const TOKEN_COLUMNS: &str = "id, name, created_at, last_used_at, revoked_at";
const SECRET_PREFIX: &str = "scomp_";
const SECRET_RANDOM_BYTES: usize = 32;

/// API token metadata; the secret itself is never stored.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ApiToken {
    pub id: i64,
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
}

impl ApiToken {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            created_at: row.get(2)?,
            last_used_at: row.get(3)?,
            revoked_at: row.get(4)?,
        })
    }
}

fn generate_secret() -> Result<String, StoreError> {
    Ok(format!(
        "{SECRET_PREFIX}{}",
        random_hex(SECRET_RANDOM_BYTES)?
    ))
}

impl Store {
    /// Creates a token and returns its row with the plaintext secret, shown once.
    pub fn token_create(&self, name: &str) -> Result<(ApiToken, String), StoreError> {
        let secret = generate_secret()?;
        let token_hash = hash_secret(&secret);
        let token = self.with_conn(|conn| {
            Ok(conn.query_row(
                &format!(
                    "INSERT INTO api_tokens (name, token_hash, created_at) \
                     VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ','now')) \
                     RETURNING {TOKEN_COLUMNS}"
                ),
                params![name, token_hash],
                ApiToken::from_row,
            )?)
        })?;
        Ok((token, secret))
    }

    /// Replaces the secret of an active token; `None` for an unknown or revoked id.
    pub fn token_rotate(&self, id: i64) -> Result<Option<(ApiToken, String)>, StoreError> {
        let secret = generate_secret()?;
        let token_hash = hash_secret(&secret);
        let token = self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    &format!(
                        "UPDATE api_tokens SET token_hash = ?1, last_used_at = NULL \
                         WHERE id = ?2 AND revoked_at IS NULL RETURNING {TOKEN_COLUMNS}"
                    ),
                    params![token_hash, id],
                    ApiToken::from_row,
                )
                .optional()?)
        })?;
        Ok(token.map(|token| (token, secret)))
    }

    /// Returns `true` when an active token was revoked by this call.
    pub fn token_revoke(&self, id: i64) -> Result<bool, StoreError> {
        self.with_conn(|conn| {
            let revoked = conn.execute(
                "UPDATE api_tokens SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                 WHERE id = ?1 AND revoked_at IS NULL",
                params![id],
            )?;
            Ok(revoked == 1)
        })
    }

    /// Deletes a revoked token permanently; returns `true` when a revoked row was removed.
    pub fn token_delete(&self, id: i64) -> Result<bool, StoreError> {
        self.with_conn(|conn| {
            let deleted = conn.execute(
                "DELETE FROM api_tokens WHERE id = ?1 AND revoked_at IS NOT NULL",
                params![id],
            )?;
            Ok(deleted == 1)
        })
    }

    pub fn token_list(&self) -> Result<Vec<ApiToken>, StoreError> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {TOKEN_COLUMNS} FROM api_tokens ORDER BY id"
            ))?;
            let tokens = statement
                .query_map([], ApiToken::from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(tokens)
        })
    }

    /// Returns `true` for an active token secret and records its use.
    pub fn token_verify(&self, secret: &str) -> Result<bool, StoreError> {
        let token_hash = hash_secret(secret);
        self.with_conn(|conn| {
            let updated = conn.execute(
                "UPDATE api_tokens SET last_used_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                 WHERE token_hash = ?1 AND revoked_at IS NULL",
                params![token_hash],
            )?;
            Ok(updated == 1)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn secret_has_expected_shape() -> TestResult {
        let (_, secret) = Store::open_in_memory()?.token_create("cli")?;
        assert_eq!(secret.len(), 70);
        assert!(secret.starts_with(SECRET_PREFIX));
        Ok(())
    }

    #[test]
    fn verify_follows_rotate_and_revoke() -> TestResult {
        let store = Store::open_in_memory()?;
        let (token, old_secret) = store.token_create("cli")?;
        assert!(store.token_verify(&old_secret)?);
        assert!(!store.token_verify("scomp_unknown")?);

        let (_, new_secret) = store
            .token_rotate(token.id)?
            .ok_or("rotate returned None for an active token")?;
        assert!(!store.token_verify(&old_secret)?);
        assert!(store.token_verify(&new_secret)?);

        assert!(store.token_revoke(token.id)?);
        assert!(!store.token_revoke(token.id)?);
        assert!(!store.token_verify(&new_secret)?);
        assert!(store.token_rotate(token.id)?.is_none());
        assert_eq!(store.token_list()?.len(), 1);
        Ok(())
    }

    #[test]
    fn delete_removes_only_revoked_tokens() -> TestResult {
        let store = Store::open_in_memory()?;
        let (token, secret) = store.token_create("cli")?;

        assert!(!store.token_delete(token.id)?);
        assert_eq!(store.token_list()?.len(), 1);
        assert!(store.token_verify(&secret)?);

        assert!(!store.token_delete(999_999)?);

        assert!(store.token_revoke(token.id)?);
        assert!(store.token_delete(token.id)?);
        assert!(!store.token_delete(token.id)?);
        assert!(store.token_list()?.is_empty());
        assert!(!store.token_verify(&secret)?);
        Ok(())
    }
}
