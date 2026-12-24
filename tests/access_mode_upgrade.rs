use camino::Utf8PathBuf;
use moyai::{
    config::{AccessMode, ResolvedConfig},
    session::{
        ProjectRepository, SessionProviderConnection, SessionSelector, SessionService,
        SessionStartRequest, resolved_config_for_session,
    },
    storage::{SqliteStore, StoragePaths, StoreBundle},
    workspace::WorkspaceDiscovery,
};

#[tokio::test]
async fn resume_legacy_and_current_sessions_without_rewriting_the_saved_mode() {
    let temp = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let paths = StoragePaths {
        data_dir: root.join("data"),
        database_path: root.join("data/moyai.sqlite3"),
        truncation_dir: root.join("data/truncation"),
    };
    let dir = root.join("work");
    std::fs::create_dir(&dir).unwrap();
    for (raw, expected) in [
        ("default", AccessMode::AutoReview),
        ("normal", AccessMode::AutoReview),
        ("auto_review", AccessMode::AutoReview),
        ("full_access", AccessMode::FullAccess),
    ] {
        let config: moyai::config::model::PartialResolvedConfig =
            toml::from_str(&format!("[permissions]\naccess_mode = \"{raw}\"")).unwrap();
        assert_eq!(config.permissions.unwrap().access_mode.unwrap(), expected);
        let mut global = ResolvedConfig::default();
        global.permissions.access_mode = expected.next();
        let ws = WorkspaceDiscovery::discover_fixed_root(&dir, &global).unwrap();
        let sqlite = SqliteStore::open(&paths).unwrap();
        sqlite.migrate().unwrap();
        let store = StoreBundle::new(sqlite);
        store
            .project_repo()
            .upsert_project(ws.project_id, &dir, "upgrade", "none")
            .await
            .unwrap();
        let svc = SessionService::new(store);
        let request = |selector| SessionStartRequest {
            selector,
            title: Some("saved".to_owned()),
            cwd: dir.clone(),
            model: global.model.model.clone(),
            base_url: global.model.base_url.clone(),
            access_mode: global.permissions.access_mode,
            provider_connection: Some(SessionProviderConnection::from_model_config(&global.model)),
        };
        let id = svc
            .start_or_resume(request(SessionSelector::New), ws.clone())
            .await
            .unwrap()
            .session
            .id;
        drop(svc);
        let db = rusqlite::Connection::open(paths.database_path.as_std_path()).unwrap();
        db.execute(
            "UPDATE sessions SET access_mode=?1 WHERE id=?2",
            [raw, &id.to_string()],
        )
        .unwrap();
        let sqlite = SqliteStore::open(&paths).unwrap();
        sqlite.migrate().unwrap();
        let store = StoreBundle::new(sqlite);
        let svc = SessionService::new(store.clone());
        let session = svc
            .start_or_resume(request(SessionSelector::ById(id)), ws)
            .await
            .unwrap()
            .session;
        assert_eq!(session.access_mode, expected);
        assert_eq!(
            resolved_config_for_session(&global, &session)
                .permissions
                .access_mode,
            expected
        );
        let saved = || {
            db.query_row(
                "SELECT access_mode FROM sessions WHERE id=?1",
                [id.to_string()],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
        };
        assert_eq!(saved(), raw);
        let update = store
            .session_repo()
            .compare_and_set_root_session_access_mode(id, expected, expected.next())
            .await
            .unwrap()
            .unwrap();
        assert!(update.changed);
        assert_eq!(saved(), expected.next().as_str());
    }
    assert!(
        toml::from_str::<moyai::config::model::PartialResolvedConfig>(
            "[permissions]\naccess_mode='unrecognized'"
        )
        .is_err()
    );
}
