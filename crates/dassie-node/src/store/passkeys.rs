//! Payment credentials are unique and bounded across all hostnames.
use super::{Cached, Store, StoreError, from_sql_time, to_sql_time};
use rusqlite::{OptionalExtension, params};

pub(crate) const MAX_PASSKEYS: u32 = 16;
pub(crate) const MAX_NAME_BYTES: usize = 64;
pub(crate) const MAX_ID_BYTES: usize = 1023;

pub(crate) struct Passkey {
    pub id: u64,
    pub name: String,
    pub rp_id: String,
    pub created_at_ms: u64,
}

pub(crate) struct Credential<'a> {
    pub id: &'a [u8],
    pub public_key: [u8; 65],
    pub sign_count: u32,
}

/// The local handle is never reused, even if a credential is registered again.
pub(crate) struct OfferedKey {
    pub handle: i64,
    pub id: Vec<u8>,
}

impl Store {
    pub(crate) fn payment_keys(&self, rp: &str) -> Result<Vec<OfferedKey>, StoreError> {
        let connection = self.lock();
        let mut stmt = connection.prepare_cached(
            "SELECT id, credential_id FROM payment_passkeys WHERE rp_id=?1 ORDER BY id LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![rp, MAX_PASSKEYS], |row| {
            Ok(OfferedKey {
                handle: row.get(0)?,
                id: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn payment_key(
        &self,
        rp: &str,
        id: &[u8],
    ) -> Result<Option<(i64, Vec<u8>)>, StoreError> {
        Ok(self
            .lock()
            .query_row_cached(
                "SELECT id, public_key FROM payment_passkeys WHERE rp_id=?1 AND credential_id=?2",
                params![rp, id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    pub(crate) fn passkeys(&self) -> Result<Vec<Passkey>, StoreError> {
        let connection = self.lock();
        let mut stmt = connection.prepare_cached(
            "SELECT id, name, rp_id, created_at_ms FROM payment_passkeys ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([MAX_PASSKEYS], |row| {
            Ok(Passkey {
                id: row.get::<_, i64>(0)?.unsigned_abs(),
                name: row.get(1)?,
                rp_id: row.get(2)?,
                created_at_ms: from_sql_time(row.get(3)?),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn excluded_credentials(&self, rp: &str) -> Result<Vec<Vec<u8>>, StoreError> {
        Ok(self.payment_keys(rp)?.into_iter().map(|k| k.id).collect())
    }

    /// Check capacity and uniqueness in the insert itself, without evicting
    /// any existing credential or letting a duplicate replace its key.
    pub(crate) fn add_passkey(
        &self,
        rp: &str,
        name: &str,
        key: &Credential<'_>,
        now: u64,
    ) -> Result<bool, StoreError> {
        Ok(self.lock().execute_cached(
            "INSERT INTO payment_passkeys (name, rp_id, credential_id, public_key, sign_count, created_at_ms)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6 WHERE (SELECT count(*) FROM payment_passkeys) < ?7
             ON CONFLICT(credential_id) DO NOTHING",
            params![name, rp, key.id, key.public_key.as_slice(), key.sign_count, to_sql_time(now), MAX_PASSKEYS],
        )? == 1)
    }

    pub(crate) fn rename_passkey(&self, id: i64, name: &str) -> Result<bool, StoreError> {
        Ok(self.lock().execute_cached(
            "UPDATE payment_passkeys SET name = ?1 WHERE id = ?2",
            params![name, id],
        )? == 1)
    }

    pub(crate) fn revoke_passkey(&self, id: i64) -> Result<bool, StoreError> {
        Ok(self
            .lock()
            .execute_cached("DELETE FROM payment_passkeys WHERE id = ?1", [id])?
            == 1)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    #[test]
    fn bounded_persistent_and_scoped_by_hostname() {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open(dir.path()).unwrap();
        let key = Credential {
            id: &[1],
            public_key: [4; 65],
            sign_count: 0,
        };
        assert!(db.add_passkey("one.test", "Laptop", &key, 5).unwrap());
        assert!(!db.add_passkey("one.test", "Duplicate", &key, 6).unwrap());
        let id = i64::try_from(db.passkeys().unwrap()[0].id).unwrap();
        assert!(db.rename_passkey(id, "Office").unwrap());
        drop(db);
        let db = Store::open(dir.path()).unwrap();
        assert_eq!(db.passkeys().unwrap()[0].name, "Office");
        assert_eq!(db.excluded_credentials("one.test").unwrap(), [vec![1]]);
        assert!(db.excluded_credentials("two.test").unwrap().is_empty());
        for i in 1..MAX_PASSKEYS {
            let other = Credential {
                id: &i.to_be_bytes(),
                ..key
            };
            assert!(db.add_passkey("two.test", "Device", &other, 7).unwrap());
        }
        let another = Credential { id: &[9], ..key };
        assert!(!db.add_passkey("two.test", "Overflow", &another, 8).unwrap());
        assert!(db.revoke_passkey(id).unwrap());
        assert!(db.add_passkey("two.test", "New", &another, 9).unwrap());
        assert!(!db.revoke_passkey(id).unwrap());
        assert!(db.excluded_credentials("one.test").unwrap().is_empty());
    }
}
