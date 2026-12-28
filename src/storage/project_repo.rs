use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use camino::{Utf8Path, Utf8PathBuf};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::error::StorageError;
use crate::runtime::{Clock, SystemClock};
use crate::session::{ProjectId, ProjectRecord, ProjectRepository, SessionId};
use crate::storage::session_repo::mutation_blocker_for_project_in_connection;

#[derive(Clone)]
pub struct SqliteProjectRepository {
    connection: Arc<Mutex<Connection>>,
}

fn project_for_root_in_connection(
    connection: &Connection,
    root: &Utf8Path,
) -> Result<Option<ProjectRecord>, StorageError> {
    let mut statement = connection.prepare(
        "SELECT id,root_path,display_name,vcs_kind,created_at_ms,updated_at_ms FROM projects",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;
    let mut matched = None;
    for row in rows {
        let (id, path, display_name, vcs_kind, created_at_ms, updated_at_ms) = row?;
        let path = Utf8PathBuf::from(path);
        if !crate::workspace::PathGuard::same_path_identity(root, &path) {
            continue;
        }
        if !crate::workspace::PathGuard::security_path_is_within(root, &path)
            .map_err(|error| StorageError::Message(error.to_string()))?
            || !crate::workspace::PathGuard::security_path_is_within(&path, root)
                .map_err(|error| StorageError::Message(error.to_string()))?
        {
            continue;
        }
        if matched.is_some() {
            return Err(StorageError::Message(format!(
                "workspace root `{root}` has multiple saved project owners; preserve their histories and choose the intended project"
            )));
        }
        matched = Some(ProjectRecord {
            id: id.parse().map_err(|error| {
                StorageError::Message(format!("invalid stored project identity: {error}"))
            })?,
            root_path: path,
            display_name,
            vcs_kind,
            created_at_ms,
            updated_at_ms,
        });
    }
    Ok(matched)
}

/// Read the existing project's purpose without opening or migrating a Store.
/// Only the product's exact, non-Git temporary workspaces are reset data.
pub(crate) fn cleanup_preserved_workspace_roots(
    connection: &Connection,
    data: &Utf8Path,
) -> Result<Vec<Utf8PathBuf>, StorageError> {
    let columns = connection
        .prepare("PRAGMA table_info(projects)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    if !columns.iter().any(|name| name == "root_path")
        || !columns.iter().any(|name| name == "vcs_kind")
    {
        return Err(StorageError::Message(
            "保存済みプロジェクトの作業フォルダーを確認できません。データは削除していません。"
                .into(),
        ));
    }
    let purpose = if columns.iter().any(|name| name == "remote_temp_profile_id") {
        " WHERE remote_temp_profile_id IS NULL"
    } else {
        ""
    };
    let mut statement =
        connection.prepare(&format!("SELECT root_path,vcs_kind FROM projects{purpose}"))?;
    let projects = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let internal = crate::user_data::internal_desktop_project_roots(data);
    let mut preserved = Vec::new();
    for (root, vcs_kind) in projects {
        let root = Utf8PathBuf::from(root);
        if !root.is_absolute() {
            return Err(StorageError::Message(format!(
                "保存済みプロジェクトの作業フォルダーが絶対パスではありません。削除していません: {root}"
            )));
        }
        let mut temporary = false;
        if vcs_kind == "none" {
            for path in &internal {
                if crate::workspace::PathGuard::security_path_is_within(&root, path)
                    .map_err(|error| StorageError::Message(error.to_string()))?
                    && crate::workspace::PathGuard::security_path_is_within(path, &root)
                        .map_err(|error| StorageError::Message(error.to_string()))?
                {
                    temporary = match std::fs::symlink_metadata(root.join(".git")) {
                        Ok(_) => false,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                        Err(error) => {
                            return Err(StorageError::Message(format!(
                                "作業フォルダーのGit状態を確認できません。削除していません: {root}: {error}"
                            )));
                        }
                    };
                    break;
                }
            }
        }
        if !temporary {
            preserved.push(root);
        }
    }
    Ok(preserved)
}

impl SqliteProjectRepository {
    pub fn new(connection: Arc<Mutex<Connection>>) -> Self {
        Self { connection }
    }

    pub(crate) fn project_for_root(
        &self,
        root: &Utf8Path,
    ) -> Result<Option<ProjectRecord>, StorageError> {
        project_for_root_in_connection(
            &self.connection.lock().expect("sqlite mutex poisoned"),
            root,
        )
    }

    /// A root discovered at startup may have a saved identity from before its
    /// product-owned data directory moved. Reuse that owner atomically.
    pub(crate) async fn open_project_for_root(
        &self,
        id: ProjectId,
        root_path: &Utf8Path,
        display_name: &str,
        vcs_kind: &str,
    ) -> Result<ProjectRecord, StorageError> {
        self.upsert_project_with_purpose(id, root_path, display_name, vcs_kind, None, true)
    }
    /// Internal temporary workspaces acquire their purpose atomically with project creation.
    /// A normal upsert preserves purpose; it can never promote an ordinary project.
    pub(crate) async fn upsert_remote_temp_project(
        &self,
        id: ProjectId,
        root_path: &Utf8Path,
        display_name: &str,
        profile_id: ulid::Ulid,
    ) -> Result<ProjectRecord, StorageError> {
        self.upsert_project_with_purpose(
            id,
            root_path,
            display_name,
            "none",
            Some(profile_id),
            true,
        )
    }

    fn upsert_project_with_purpose(
        &self,
        id: ProjectId,
        root_path: &Utf8Path,
        display_name: &str,
        vcs_kind: &str,
        remote_temp_profile_id: Option<ulid::Ulid>,
        reuse_root_owner: bool,
    ) -> Result<ProjectRecord, StorageError> {
        let now = SystemClock.now_ms();
        let mut connection = self.connection.lock().expect("sqlite mutex poisoned");
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let saved = if reuse_root_owner {
            project_for_root_in_connection(&transaction, root_path)?
        } else {
            None
        };
        let id = saved.as_ref().map_or(id, |project| project.id);
        let root_path = saved
            .as_ref()
            .map_or(root_path, |project| project.root_path.as_path());
        let existing_id_for_root = transaction
            .query_row(
                "SELECT id FROM projects WHERE root_path = ?1",
                params![root_path.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if existing_id_for_root
            .as_deref()
            .is_some_and(|existing| existing != id.to_string())
        {
            return Err(StorageError::Message(format!(
                "project root `{root_path}` is already owned by project {}",
                existing_id_for_root.expect("checked existing project id")
            )));
        }
        let existing = transaction
            .query_row(
                "SELECT root_path, remote_temp_profile_id FROM projects WHERE id = ?1",
                params![id.to_string()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        if let Some((existing_root, existing_purpose)) = existing {
            if existing_root != root_path.as_str() {
                return Err(StorageError::Message(format!(
                    "project {id} is already bound to root `{existing_root}`"
                )));
            }
            if let Some(profile) = remote_temp_profile_id
                && existing_purpose.as_deref() != Some(profile.to_string().as_str())
            {
                return Err(StorageError::Message(
                    "ordinary or another receiver's project cannot become a remote temp workspace"
                        .into(),
                ));
            }
        }
        transaction.execute(
            "INSERT INTO projects (id, root_path, display_name, vcs_kind, created_at_ms, updated_at_ms, remote_temp_profile_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 display_name=excluded.display_name,
                 vcs_kind=excluded.vcs_kind,
                 updated_at_ms=excluded.updated_at_ms",
            params![id.to_string(), root_path.as_str(), display_name, vcs_kind, now, now, remote_temp_profile_id.map(|id| id.to_string())],
        )?;
        let project = transaction.query_row(
            "SELECT root_path, display_name, vcs_kind, created_at_ms, updated_at_ms
             FROM projects WHERE id = ?1",
            params![id.to_string()],
            |row| {
                Ok(ProjectRecord {
                    id,
                    root_path: row.get::<_, String>(0)?.into(),
                    display_name: row.get(1)?,
                    vcs_kind: row.get(2)?,
                    created_at_ms: row.get(3)?,
                    updated_at_ms: row.get(4)?,
                })
            },
        )?;
        transaction.commit()?;
        Ok(project)
    }
}

#[async_trait(?Send)]
impl ProjectRepository for SqliteProjectRepository {
    async fn upsert_project(
        &self,
        id: ProjectId,
        root_path: &Utf8Path,
        display_name: &str,
        vcs_kind: &str,
    ) -> Result<ProjectRecord, StorageError> {
        self.upsert_project_with_purpose(id, root_path, display_name, vcs_kind, None, false)
    }

    async fn get_project(&self, id: ProjectId) -> Result<ProjectRecord, StorageError> {
        let connection = self.connection.lock().expect("sqlite mutex poisoned");
        connection.query_row(
            "SELECT id, root_path, display_name, vcs_kind, created_at_ms, updated_at_ms FROM projects WHERE id = ?1",
            params![id.to_string()],
            |row| {
                Ok(ProjectRecord {
                    id,
                    root_path: row.get::<_, String>(1)?.into(),
                    display_name: row.get(2)?,
                    vcs_kind: row.get(3)?,
                    created_at_ms: row.get(4)?,
                    updated_at_ms: row.get(5)?,
                })
            },
        ).map_err(StorageError::from)
    }

    async fn list_projects(&self, limit: usize) -> Result<Vec<ProjectRecord>, StorageError> {
        let connection = self.connection.lock().expect("sqlite mutex poisoned");
        let mut statement = connection.prepare(
            "SELECT projects.id,
                    projects.root_path,
                    projects.display_name,
                    projects.vcs_kind,
                    projects.created_at_ms,
                    projects.updated_at_ms,
                    COALESCE(MAX(sessions.updated_at_ms), projects.updated_at_ms) AS last_activity_ms
             FROM projects
             LEFT JOIN sessions ON sessions.project_id = projects.id
             WHERE projects.remote_temp_profile_id IS NULL
             GROUP BY projects.id
             ORDER BY projects.created_at_ms ASC, lower(projects.display_name) ASC, lower(projects.root_path) ASC
             LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit as i64], |row| {
            Ok(ProjectRecord {
                id: row.get::<_, String>(0)?.parse().map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
                root_path: row.get::<_, String>(1)?.into(),
                display_name: row.get(2)?,
                vcs_kind: row.get(3)?,
                created_at_ms: row.get(4)?,
                updated_at_ms: row.get(5)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    async fn delete_project(&self, id: ProjectId) -> Result<(), StorageError> {
        self.delete_project_checked(id, None).await
    }
}

impl SqliteProjectRepository {
    /// Recheck the complete local history owner set in the same transaction
    /// that erases the project. Hub was consulted before this transaction; a
    /// newly admitted and already completed turn must still invalidate it.
    pub(crate) async fn delete_project_checked(
        &self,
        id: ProjectId,
        expected_revisions: Option<&[(SessionId, u64)]>,
    ) -> Result<(), StorageError> {
        let mut connection = self.connection.lock().expect("sqlite mutex poisoned");
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected_revisions) = expected_revisions {
            let mut statement = tx.prepare(
                "SELECT session.id, revision.revision
                 FROM sessions AS session
                 INNER JOIN session_admission_revisions AS revision ON revision.session_id=session.id
                 WHERE session.project_id=?1 ORDER BY session.id",
            )?;
            let actual = statement
                .query_map(params![id.to_string()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut expected = expected_revisions
                .iter()
                .map(|(session_id, revision)| {
                    Ok((
                        session_id.to_string(),
                        i64::try_from(*revision).map_err(|_| {
                            StorageError::Message("project chat revision is invalid".into())
                        })?,
                    ))
                })
                .collect::<Result<Vec<_>, StorageError>>()?;
            expected.sort();
            if actual != expected {
                return Err(StorageError::Message(
                    "project chats changed while Hub work was being checked; refresh before deleting"
                        .into(),
                ));
            }
        }
        let has_remote_job: bool = tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM remote_agent_jobs AS job
                 INNER JOIN sessions AS session ON session.id = job.session_id
                 WHERE session.project_id = ?1
             )",
            params![id.to_string()],
            |row| row.get(0),
        )?;
        if has_remote_job {
            return Err(StorageError::Message(
                "遠隔タスクの実行記録があるため、この中間版ではプロジェクトを削除できません".into(),
            ));
        }
        let active_session_id = mutation_blocker_for_project_in_connection(&tx, id)?;
        if let Some(active_session_id) = active_session_id {
            return Err(StorageError::Message(format!(
                "project {id} contains active or pending session {active_session_id}; stop it before deleting the project"
            )));
        }
        tx.execute(
            "DELETE FROM harness_replay_reports
             WHERE run_id IN (
                 SELECT id FROM harness_runs
                 WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)
             )",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM harness_gate_results
             WHERE run_id IN (
                 SELECT id FROM harness_runs
                 WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)
             )",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM harness_contracts
             WHERE run_id IN (
                 SELECT id FROM harness_runs
                 WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)
             )",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM harness_artifacts
             WHERE run_id IN (
                 SELECT id FROM harness_runs
                 WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)
             )",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM harness_events
             WHERE run_id IN (
                 SELECT id FROM harness_runs
                 WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)
             )",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM harness_runs
             WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM agent_owner_resume_requests
             WHERE owner_session_id IN (
                       SELECT id FROM sessions WHERE project_id = ?1
                   )
                OR source_session_id IN (
                       SELECT id FROM sessions WHERE project_id = ?1
                   )",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM agent_deferred_completions
             WHERE agent_session_id IN (
                       SELECT id FROM sessions WHERE project_id = ?1
                   )
                OR parent_session_id IN (
                       SELECT id FROM sessions WHERE project_id = ?1
                   )",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM agent_completion_handoffs
             WHERE child_session_id IN (
                       SELECT id FROM sessions WHERE project_id = ?1
                   )
                OR parent_session_id IN (
                       SELECT id FROM sessions WHERE project_id = ?1
                   )",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM turn_steer_inputs
             WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM agent_mailbox_messages
             WHERE root_session_id IN (SELECT id FROM sessions WHERE project_id = ?1)
                OR recipient_session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM protocol_turn_items
             WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM protocol_history_items
             WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM protocol_runtime_events
             WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM protocol_item_append_order
             WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM protocol_turn_sequence_allocators
             WHERE session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
            params![id.to_string()],
        )?;
        let mut edge_statement = tx.prepare(
            "SELECT edge.child_session_id
             FROM session_spawn_edges AS edge
             INNER JOIN sessions AS root ON root.id = edge.root_session_id
             WHERE root.project_id = ?1
             ORDER BY
                 (LENGTH(edge.agent_path) - LENGTH(REPLACE(edge.agent_path, '/', ''))) DESC,
                 edge.created_at_ms DESC,
                 edge.child_session_id ASC",
        )?;
        let edge_child_ids = edge_statement
            .query_map(params![id.to_string()], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(edge_statement);
        for child_session_id in edge_child_ids {
            tx.execute(
                "DELETE FROM session_spawn_edges WHERE child_session_id = ?1",
                params![child_session_id],
            )?;
        }
        tx.execute(
            "DELETE FROM sessions WHERE project_id = ?1",
            params![id.to_string()],
        )?;
        crate::storage::project_memory::forget(&tx, id, None)?;
        tx.execute(
            "DELETE FROM projects WHERE id = ?1",
            params![id.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::config::AccessMode;
    use crate::protocol::TurnId;
    use crate::session::{NewSession, SessionRepository};
    use crate::storage::{SqliteStore, StoragePaths, StoreBundle};

    use super::*;

    fn project_store_fixture() -> (StoreBundle, camino::Utf8PathBuf) {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = camino::Utf8PathBuf::from_path_buf(temp.keep().join("data")).expect("utf8");
        let paths = StoragePaths {
            data_dir: data_dir.clone(),
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
        };
        let sqlite = SqliteStore::open(&paths).expect("store");
        sqlite.migrate().expect("migrate");
        (StoreBundle::new(sqlite), data_dir)
    }

    fn project_repo_fixture() -> (SqliteProjectRepository, camino::Utf8PathBuf) {
        let (store, data_dir) = project_store_fixture();
        (store.project_repo(), data_dir)
    }

    #[tokio::test]
    async fn opening_saved_root_reuses_canonical_identity_without_changing_its_purpose() {
        let (repo, root) = project_repo_fixture();
        let owner = ProjectId::new();
        let profile = ulid::Ulid::new();
        repo.upsert_remote_temp_project(owner, &root, "temporary", profile)
            .await
            .unwrap();
        let reopened = repo
            .open_project_for_root(ProjectId::new(), &root, "reopened", "none")
            .await
            .unwrap();
        assert_eq!(reopened.id, owner);
        assert!(repo.list_projects(10).await.unwrap().is_empty());
        assert!(
            repo.upsert_remote_temp_project(
                ProjectId::new(),
                &root,
                "other receiver",
                ulid::Ulid::new()
            )
            .await
            .is_err()
        );

        let ordinary = root.join("ordinary");
        std::fs::create_dir_all(&ordinary).unwrap();
        let ordinary_owner = ProjectId::new();
        repo.upsert_project(ordinary_owner, &ordinary, "ordinary", "none")
            .await
            .unwrap();
        assert!(
            repo.upsert_remote_temp_project(
                ProjectId::new(),
                &ordinary,
                "must not promote",
                profile
            )
            .await
            .is_err()
        );
        assert_eq!(repo.list_projects(10).await.unwrap()[0].id, ordinary_owner);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn saved_root_slash_alias_reuses_identity_and_ambiguous_owners_are_rejected() {
        let (repo, root) = project_repo_fixture();
        let alias = Utf8PathBuf::from(root.as_str().replace('\\', "/"));
        assert_ne!(root.as_str(), alias.as_str());
        let owner = ProjectId::new();
        repo.upsert_project(owner, &alias, "saved", "none")
            .await
            .unwrap();
        let reopened = repo
            .open_project_for_root(ProjectId::new(), &root, "reopened", "none")
            .await
            .unwrap();
        assert_eq!(reopened.id, owner);
        assert_eq!(reopened.root_path, alias);
        assert_eq!(repo.list_projects(10).await.unwrap().len(), 1);

        // Older raw-string callers could persist a second owner for the same
        // Windows directory. Opening it must not choose or merge histories.
        repo.upsert_project(ProjectId::new(), &root, "second owner", "none")
            .await
            .unwrap();
        let error = repo
            .open_project_for_root(ProjectId::new(), &root, "must not commit", "none")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("multiple saved project owners"));
        assert!(repo.project_for_root(&root).is_err());
        let projects = repo.list_projects(10).await.unwrap();
        assert_eq!(projects.len(), 2);
        assert!(
            projects
                .iter()
                .all(|project| project.display_name != "must not commit")
        );
    }

    #[tokio::test]
    async fn root_identity_collision_is_rejected_without_mutating_the_existing_project() {
        let (repo, root) = project_repo_fixture();
        let owner_id = ProjectId::new();
        repo.upsert_project(owner_id, &root, "original", "git")
            .await
            .expect("seed project");

        let error = repo
            .upsert_project(ProjectId::new(), &root, "must not commit", "none")
            .await
            .expect_err("same root with a different id must fail before mutation");

        assert!(error.to_string().contains("already owned"));
        let preserved = repo.get_project(owner_id).await.expect("preserved project");
        assert_eq!(preserved.display_name, "original");
        assert_eq!(preserved.vcs_kind, "git");
    }

    #[tokio::test]
    async fn project_id_collision_is_rejected_without_rebinding_its_root() {
        let (repo, root) = project_repo_fixture();
        let owner_id = ProjectId::new();
        repo.upsert_project(owner_id, &root, "original", "git")
            .await
            .expect("seed project");
        let other_root = root.join("other");

        let error = repo
            .upsert_project(owner_id, &other_root, "must not commit", "none")
            .await
            .expect_err("same id with a different root must fail before mutation");

        assert!(error.to_string().contains("already bound"));
        let preserved = repo.get_project(owner_id).await.expect("preserved project");
        assert_eq!(preserved.root_path, root);
        assert_eq!(preserved.display_name, "original");
        assert_eq!(preserved.vcs_kind, "git");
    }

    #[tokio::test]
    async fn checked_project_delete_rejects_new_or_changed_chats_after_hub_snapshot() {
        let (store, root) = project_store_fixture();
        let project_id = ProjectId::new();
        let repo = store.project_repo();
        repo.upsert_project(project_id, &root, "project", "none")
            .await
            .unwrap();
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id,
                title: "later chat".into(),
                cwd: root,
                model: "model".into(),
                base_url: "http://localhost:1234".into(),
                access_mode: AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .unwrap();
        assert!(
            repo.delete_project_checked(project_id, Some(&[]))
                .await
                .is_err()
        );
        assert!(
            repo.delete_project_checked(project_id, Some(&[(session.id, 999)]))
                .await
                .is_err()
        );
        assert!(repo.get_project(project_id).await.is_ok());
    }

    #[tokio::test]
    async fn delete_project_removes_protocol_turn_sequence_allocators() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = camino::Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8");
        let paths = StoragePaths {
            data_dir: data_dir.clone(),
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
        };
        let sqlite = SqliteStore::open(&paths).expect("store");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "project", "none")
            .await
            .expect("project");
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id,
                title: "session".to_string(),
                cwd: data_dir,
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("session");
        let repo = store.project_repo();
        repo.connection
            .lock()
            .expect("sqlite mutex poisoned")
            .execute(
                "INSERT INTO protocol_turn_sequence_allocators
                 (session_id, turn_id, next_sequence_no) VALUES (?1, 'turn', 1)",
                params![session.id.to_string()],
            )
            .expect("allocator");

        repo.delete_project(project_id)
            .await
            .expect("delete project");

        let allocator_count = repo
            .connection
            .lock()
            .expect("sqlite mutex poisoned")
            .query_row(
                "SELECT COUNT(*) FROM protocol_turn_sequence_allocators WHERE session_id = ?1",
                params![session.id.to_string()],
                |row| row.get::<_, i64>(0),
            )
            .expect("allocator count");
        assert_eq!(allocator_count, 0);
    }

    #[tokio::test]
    async fn delete_project_removes_recursive_agent_edges_leaf_first() {
        let (store, data_dir) = project_store_fixture();
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "recursive project", "none")
            .await
            .expect("project");
        let repository = store.session_repo();
        let mut sessions = Vec::new();
        for title in ["root", "worker", "reviewer"] {
            sessions.push(
                repository
                    .create_session(NewSession {
                        project_id,
                        title: title.to_string(),
                        cwd: data_dir.clone(),
                        model: "model".to_string(),
                        base_url: "http://localhost:1234".to_string(),
                        access_mode: AccessMode::AutoReview,
                        provider_connection: None,
                    })
                    .await
                    .expect("session"),
            );
        }
        repository
            .insert_session_spawn_edge(
                sessions[0].id,
                sessions[0].id,
                sessions[1].id,
                "/root/worker",
                "worker",
            )
            .await
            .expect("worker edge");
        repository
            .insert_session_spawn_edge(
                sessions[0].id,
                sessions[1].id,
                sessions[2].id,
                "/root/worker/reviewer",
                "reviewer",
            )
            .await
            .expect("reviewer edge");

        let root_turn = TurnId::new();
        let root_admission = repository
            .admit_session_turn(sessions[0].id, root_turn)
            .await
            .expect("root admission")
            .expect("root admitted");
        let child_turn = TurnId::new();
        let child_admission = repository
            .admit_session_turn(sessions[1].id, child_turn)
            .await
            .expect("child admission")
            .expect("child admitted");
        for payload in ["delivered message", "discarded message"] {
            repository
                .append_inter_agent_communication_for_caller_turn_with_protocol_bundle_and_capacity(
                    sessions[1].id,
                    child_admission.admission_id,
                    child_turn,
                    sessions[0].id,
                    crate::protocol::InterAgentCommunication {
                        author: "/root/worker".into(),
                        recipient: "/root".into(),
                        content: crate::protocol::render_inter_agent_message(
                            crate::protocol::InterAgentMessageType::Message,
                            "/root",
                            "/root/worker",
                            payload,
                        ),
                        trigger_turn: false,
                    },
                    true,
                    true,
                )
                .expect("enqueue child message");
        }
        repository
            .deliver_pending_agent_mail_for_admitted_turn_with_selector(
                sessions[0].id,
                root_admission.admission_id,
                root_turn,
                crate::storage::session_repo::AgentMailboxDeliverySelector::AllPending,
                1,
            )
            .expect("deliver first message");
        repository
            .record_agent_tree_stop_fence(
                sessions[0].id,
                crate::protocol::TurnInterruptionCause::UserStop,
            )
            .await
            .expect("discard remaining message at Stop");
        for (session_id, admission_id, turn_id, cause) in [
            (
                sessions[0].id,
                root_admission.admission_id,
                root_turn,
                crate::protocol::TurnInterruptionCause::UserStop,
            ),
            (
                sessions[1].id,
                child_admission.admission_id,
                child_turn,
                crate::protocol::TurnInterruptionCause::TreeStopped,
            ),
        ] {
            repository
                .terminalize_admitted_turn_with_protocol_event(
                    session_id,
                    admission_id,
                    &crate::session::RunEvent::TurnTerminal {
                        session_id,
                        terminal: Box::new(crate::session::DurableTurnTerminal {
                            outcome: crate::protocol::TurnTerminalOutcome::Interrupted { cause },
                            final_response_id: None,
                            tool_call_count: 0,
                            failed_tool_count: 0,
                            change_count: 0,
                            metrics: Default::default(),
                        }),
                    },
                    turn_id,
                    None,
                    None,
                )
                .await
                .expect("settle stopped owner");
        }
        let states = {
            let project_repository = store.project_repo();
            let connection = project_repository.connection.lock().expect("sqlite mutex");
            let mut statement = connection
                .prepare("SELECT state FROM agent_mailbox_messages ORDER BY state")
                .expect("mailbox query");
            statement
                .query_map([], |row| row.get::<_, String>(0))
                .expect("mailbox states")
                .collect::<Result<Vec<_>, _>>()
                .expect("mailbox rows")
        };
        assert_eq!(states, ["delivered", "discarded"]);
        SqliteStore::open(store.paths())
            .expect("reopen valid mailbox database")
            .migrate()
            .expect("mailbox identities are valid before deletion");

        store
            .project_repo()
            .delete_project(project_id)
            .await
            .expect("delete recursive project");

        let project_repository = store.project_repo();
        let connection = project_repository.connection.lock().expect("sqlite mutex");
        let counts = (
            connection
                .query_row(
                    "SELECT COUNT(*) FROM projects WHERE id = ?1",
                    params![project_id.to_string()],
                    |row| row.get::<_, i64>(0),
                )
                .expect("project count"),
            connection
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE project_id = ?1",
                    params![project_id.to_string()],
                    |row| row.get::<_, i64>(0),
                )
                .expect("session count"),
            connection
                .query_row("SELECT COUNT(*) FROM session_spawn_edges", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("edge count"),
        );
        assert_eq!(counts, (0, 0, 0));
    }

    #[tokio::test]
    async fn repository_project_delete_rejects_durable_active_sessions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = camino::Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8");
        let paths = StoragePaths {
            data_dir: data_dir.clone(),
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
        };
        let sqlite = SqliteStore::open(&paths).expect("store");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "project", "none")
            .await
            .expect("project");
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id,
                title: "session".to_string(),
                cwd: data_dir,
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("session");
        store
            .session_repo()
            .admit_session_turn(session.id, TurnId::new())
            .await
            .expect("admission")
            .expect("admitted");

        let error = store
            .project_repo()
            .delete_project(project_id)
            .await
            .expect_err("active session must block direct repository deletion");
        assert!(error.to_string().contains(&session.id.to_string()));
        assert!(store.session_repo().get_session(session.id).await.is_ok());
        assert!(store.project_repo().get_project(project_id).await.is_ok());
    }

    #[tokio::test]
    async fn repository_project_delete_rejects_runtime_corruption_before_any_delete() {
        let (store, data_dir) = project_store_fixture();
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "project", "none")
            .await
            .expect("project");
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id,
                title: "corrupt session".to_string(),
                cwd: data_dir,
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("session");
        let retained_turn_id = TurnId::new().to_string();
        store
            .session_repo()
            .inject_raw_runtime_state_for_corruption_test(
                session.id,
                "completed",
                None,
                Some(&retained_turn_id),
                None,
            )
            .expect("inject partial durable owner");

        let repository = store.project_repo();
        let error = repository
            .delete_project(project_id)
            .await
            .expect_err("runtime corruption must fail before project deletion");
        assert!(
            error
                .to_string()
                .contains("incomplete durable run admission")
        );
        let connection = repository.connection.lock().expect("sqlite mutex");
        let project_count = connection
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![project_id.to_string()],
                |row| row.get::<_, i64>(0),
            )
            .expect("project count");
        let session_count = connection
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE project_id = ?1",
                params![project_id.to_string()],
                |row| row.get::<_, i64>(0),
            )
            .expect("session count");
        assert_eq!((project_count, session_count), (1, 1));
    }

    #[tokio::test]
    async fn repository_project_delete_validates_later_corruption_after_first_active_blocker() {
        let (store, data_dir) = project_store_fixture();
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "project", "none")
            .await
            .expect("project");
        let repository = store.session_repo();
        let active_session = repository
            .create_session(NewSession {
                project_id,
                title: "active session".to_string(),
                cwd: data_dir.clone(),
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("active session");
        let corrupt_session = repository
            .create_session(NewSession {
                project_id,
                title: "corrupt session".to_string(),
                cwd: data_dir,
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("corrupt session");
        repository
            .admit_session_turn(active_session.id, TurnId::new())
            .await
            .expect("active admission")
            .expect("active session admitted");
        let corrupt_turn_id = TurnId::new();
        let corrupt_admission = repository
            .admit_session_turn(corrupt_session.id, corrupt_turn_id)
            .await
            .expect("corrupt admission")
            .expect("corrupt session admitted");
        repository
            .inject_raw_runtime_state_for_corruption_test(
                corrupt_session.id,
                "completed",
                Some(&corrupt_admission.admission_id.to_string()),
                Some(&corrupt_turn_id.to_string()),
                Some(1),
            )
            .expect("inject missing terminal state");
        let project_repository = store.project_repo();
        {
            let connection = project_repository.connection.lock().expect("sqlite mutex");
            connection
                .execute(
                    "UPDATE sessions SET updated_at_ms = ?2 WHERE id = ?1",
                    params![active_session.id.to_string(), i64::MAX - 1],
                )
                .expect("order active blocker before corrupt candidate");
        }

        let error = project_repository
            .delete_project(project_id)
            .await
            .expect_err("later corruption must override the remembered active blocker");
        assert!(error.to_string().contains("without a durable terminal"));
        let connection = project_repository.connection.lock().expect("sqlite mutex");
        let project_count = connection
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![project_id.to_string()],
                |row| row.get::<_, i64>(0),
            )
            .expect("project count");
        let session_count = connection
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE project_id = ?1",
                params![project_id.to_string()],
                |row| row.get::<_, i64>(0),
            )
            .expect("session count");
        assert_eq!((project_count, session_count), (1, 2));
    }
}
