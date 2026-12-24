use super::{SessionId, SqliteSessionRepository, StorageError};
use rusqlite::params;

/// Only the host sees this projection. A stored record never grants authority.
#[derive(Clone, Debug, serde::Serialize)]
pub struct DeferredPermission {
    pub id: String,
    #[serde(skip)]
    pub(crate) identity: String,
    pub operation: String,
    pub purpose: String,
    pub reason: String,
    pub reviewable: bool,
    pub resolved: bool,
}

impl SqliteSessionRepository {
    pub(crate) fn record_deferred_permission(
        &self,
        session: SessionId,
        item: &DeferredPermission,
    ) -> Result<(), StorageError> {
        let db = self.connection.lock().expect("sqlite mutex poisoned");
        // A recurrence invalidates a stale click, while retaining only one row.
        db.execute("INSERT INTO deferred_permissions(session_id,id,identity,operation,purpose,reason,reviewable)
                    VALUES(?1,?2,?3,?4,?5,?6,?7)
                    ON CONFLICT(session_id,identity) DO UPDATE SET
                    id=excluded.id, operation=excluded.operation, purpose=excluded.purpose,
                    reason=excluded.reason, reviewable=excluded.reviewable, resolved=0",
                    params![session.to_string(), item.id, item.identity, item.operation, item.purpose, item.reason, item.reviewable])?;
        Ok(())
    }

    pub fn deferred_permissions(
        &self,
        session: SessionId,
    ) -> Result<Vec<DeferredPermission>, StorageError> {
        let db = self.connection.lock().expect("sqlite mutex poisoned");
        let mut query = db.prepare(
            "SELECT id,identity,operation,purpose,reason,reviewable,resolved
            FROM deferred_permissions WHERE session_id=?1 ORDER BY id DESC",
        )?;
        let rows = query.query_map([session.to_string()], |r| {
            Ok(DeferredPermission {
                id: r.get(0)?,
                identity: r.get(1)?,
                operation: r.get(2)?,
                purpose: r.get(3)?,
                reason: r.get(4)?,
                reviewable: r.get(5)?,
                resolved: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub(crate) fn resolve_card(
        &self,
        session: SessionId,
        identity: &str,
    ) -> Result<(), StorageError> {
        let db = self.connection.lock().expect("sqlite mutex poisoned");
        db.execute(
            "UPDATE deferred_permissions SET resolved=1 WHERE session_id=?1 AND identity=?2",
            params![session.to_string(), identity],
        )?;
        Ok(())
    }

    pub(crate) fn consume_deferred_permission(
        &self,
        session: SessionId,
        id: &str,
        identity: &str,
    ) -> Result<bool, StorageError> {
        let db = self.connection.lock().expect("sqlite mutex poisoned");
        Ok(db.execute(
            "UPDATE deferred_permissions SET resolved=1
            WHERE session_id=?1 AND id=?2 AND identity=?3 AND resolved=0 AND reviewable=1",
            params![session.to_string(), id, identity],
        )? == 1)
    }
}
