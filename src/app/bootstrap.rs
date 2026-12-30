use std::sync::Arc;

use camino::{Utf8Path, Utf8PathBuf};

use crate::agent::{AgentLoop, PromptBuilder};
use crate::app::{App, AppProcessRuntime, RunService};
use crate::cli::{CliCommand, RunArgs};
use crate::config::{ConfigLoader, ResolvedConfig};
use crate::edit::{ChangeTracker, EditSafety, Formatter};
use crate::error::AppBootstrapError;
use crate::llm::OpenAiCompatClient;
use crate::runtime::SessionRuntimeEventHub;
use crate::session::{ProjectRepository, SessionId, SessionRecord, SessionRepository};
use crate::storage::{SqliteStore, StoragePaths, StoreBundle};
use crate::tool::context::ToolServices;
use crate::tool::registry::ToolRegistry;
use crate::tool::truncate::ToolTruncator;
use crate::workspace::{WorkspaceDiscovery, project::project_display_name};

pub struct AppBootstrap;

enum WorkspaceRootMode {
    Discover,
    FixedToStart,
    Stored(Utf8PathBuf),
    RemoteTemp(ulid::Ulid),
}

impl AppBootstrap {
    pub async fn build(command: &CliCommand) -> Result<App, AppBootstrapError> {
        crate::user_data::prepare_default_profile().map_err(AppBootstrapError::Message)?;
        let start_dir = command_directory(command)?;
        let run_args = match command {
            CliCommand::Run(args) => Some(args),
            _ => None,
        };
        let storage_paths = StoragePaths::discover()?;
        let sqlite = SqliteStore::open(&storage_paths)?;
        sqlite.migrate()?;
        let store = StoreBundle::new(sqlite);
        #[cfg(feature = "tauri-desktop")]
        if matches!(command, CliCommand::Desktop(_)) {
            let config_exists = crate::config::loader::global_config_path()?.exists();
            crate::desktop::preferences::DesktopPreferences::prepare_initial_setup(config_exists)
                .map_err(AppBootstrapError::Message)?;
            // Memory is optional, so a failure here must not stop the app from opening.
            if let Err(error) =
                crate::storage::project_memory::Memory::new(&store).enable_on_first_use()
            {
                eprintln!("Project memory: could not turn on by default: {error}");
            }
        }
        ConfigLoader::ensure_default_global_config()?;
        let restored = restore_run_session_directory(start_dir, run_args, &store).await?;
        let root_mode = restored
            .project_root
            .clone()
            .map(WorkspaceRootMode::Stored)
            .unwrap_or(WorkspaceRootMode::Discover);
        let mut app =
            Self::build_with_store_with_root_mode(&restored.directory, run_args, store, root_mode)
                .await?;
        app.resolved_run_session_id = restored.session_id;
        #[cfg(feature = "tauri-desktop")]
        if matches!(command, CliCommand::Desktop(_)) {
            app.run_service.resume_project_memory().await;
        }
        Ok(app)
    }

    pub(crate) async fn rebuild_for_directory_with_process_runtime(
        start_dir: &Utf8Path,
        process_runtime: AppProcessRuntime,
    ) -> Result<App, AppBootstrapError> {
        let config = ConfigLoader::load(start_dir, None)?;
        let store = process_runtime.store();
        Self::build_with_resolved_config(
            start_dir,
            store,
            WorkspaceRootMode::Discover,
            config,
            Some(process_runtime),
        )
        .await
    }

    pub(crate) async fn rebuild_for_session_with_process_runtime(
        session: &SessionRecord,
        process_runtime: AppProcessRuntime,
    ) -> Result<App, AppBootstrapError> {
        let store = process_runtime.store();
        let project = store.project_repo().get_project(session.project_id).await?;
        let directory = crate::session::service::normalize_stored_session_cwd_for_project(
            &project.root_path,
            session.project_id,
            &project.vcs_kind,
            &session.cwd,
        )
        .map_err(|error| AppBootstrapError::Message(error.to_string()))?;
        let config = ConfigLoader::load(&directory, None)?;
        Self::build_with_resolved_config(
            &directory,
            store,
            WorkspaceRootMode::Stored(project.root_path),
            config,
            Some(process_runtime),
        )
        .await
    }

    pub(crate) async fn rebuild_for_directory_as_workspace_root_with_process_runtime(
        start_dir: &Utf8Path,
        process_runtime: AppProcessRuntime,
    ) -> Result<App, AppBootstrapError> {
        let config = ConfigLoader::load(start_dir, None)?;
        let store = process_runtime.store();
        Self::build_with_resolved_config(
            start_dir,
            store,
            WorkspaceRootMode::FixedToStart,
            config,
            Some(process_runtime),
        )
        .await
    }

    async fn build_with_store_with_root_mode(
        start_dir: &Utf8Path,
        run_args: Option<&RunArgs>,
        store: StoreBundle,
        root_mode: WorkspaceRootMode,
    ) -> Result<App, AppBootstrapError> {
        let config = ConfigLoader::load(start_dir, run_args)?;
        Self::build_with_resolved_config(start_dir, store, root_mode, config, None).await
    }

    #[cfg(test)]
    pub(crate) async fn rebuild_for_directory_as_workspace_root_with_config(
        start_dir: &Utf8Path,
        store: StoreBundle,
        config: ResolvedConfig,
    ) -> Result<App, AppBootstrapError> {
        Self::build_with_resolved_config(
            start_dir,
            store,
            WorkspaceRootMode::FixedToStart,
            config,
            None,
        )
        .await
    }

    pub(crate) async fn rebuild_for_directory_as_workspace_root_with_process_runtime_and_config(
        start_dir: &Utf8Path,
        process_runtime: AppProcessRuntime,
        config: ResolvedConfig,
    ) -> Result<App, AppBootstrapError> {
        let store = process_runtime.store();
        Self::build_with_resolved_config(
            start_dir,
            store,
            WorkspaceRootMode::FixedToStart,
            config,
            Some(process_runtime),
        )
        .await
    }

    pub(crate) async fn rebuild_for_remote_temp_with_process_runtime_and_config(
        start_dir: &Utf8Path,
        process_runtime: AppProcessRuntime,
        config: ResolvedConfig,
        profile_id: ulid::Ulid,
    ) -> Result<App, AppBootstrapError> {
        Self::build_with_resolved_config(
            start_dir,
            process_runtime.store(),
            WorkspaceRootMode::RemoteTemp(profile_id),
            config,
            Some(process_runtime),
        )
        .await
    }

    /// Create the process host once, including recovery of work left by a prior process.
    pub(crate) async fn create_process_runtime(
        store: StoreBundle,
    ) -> Result<AppProcessRuntime, AppBootstrapError> {
        let session_event_hub = SessionRuntimeEventHub::new(1024);
        let runtime_event_projector = crate::protocol::CanonicalRuntimeEventProjector::new(
            store.protocol_event_store(),
            store.harness_run_store(),
            session_event_hub.publisher(),
        );
        let session_service = crate::session::SessionService::new(store.clone())
            .with_runtime_event_projector(runtime_event_projector);
        session_service
            .mark_stale_running_sessions(
                "Application started without an active worker for this run; marking the prior run interrupted.",
            )
            .await
            .map_err(|error| AppBootstrapError::Message(error.to_string()))?;
        if let Err(error) = session_service.reconcile_started_harness_terminals() {
            // The canonical terminal is already durable and remains available
            // for the next startup replay. Observer repair must not rewrite or
            // reverse that semantic result.
            eprintln!(
                "warning: startup could not reconcile every committed terminal into the native harness: {error}"
            );
        }
        store
            .side_chat_repo()
            .finalize_pending_deletions()
            .map_err(|error| AppBootstrapError::Message(error.to_string()))?;
        let agent_runtime = Arc::new(crate::app::AgentRuntime::new(
            store.clone(),
            session_service.clone(),
        ));
        Ok(AppProcessRuntime::new(
            store,
            session_service,
            session_event_hub,
            agent_runtime,
        ))
    }

    async fn build_with_resolved_config(
        start_dir: &Utf8Path,
        store: StoreBundle,
        root_mode: WorkspaceRootMode,
        config: ResolvedConfig,
        process_runtime: Option<AppProcessRuntime>,
    ) -> Result<App, AppBootstrapError> {
        let remote_temp_profile = match &root_mode {
            WorkspaceRootMode::RemoteTemp(id) => Some(*id),
            _ => None,
        };
        let mut workspace = match root_mode {
            WorkspaceRootMode::Discover => WorkspaceDiscovery::discover(start_dir, &config)?,
            WorkspaceRootMode::FixedToStart | WorkspaceRootMode::RemoteTemp(_) => {
                WorkspaceDiscovery::discover_fixed_root(start_dir, &config)?
            }
            WorkspaceRootMode::Stored(root) => {
                WorkspaceDiscovery::discover_with_stored_root(start_dir, &root, &config)?
            }
        };
        let project_name = project_display_name(&workspace.root);
        let project = if let Some(profile_id) = remote_temp_profile {
            store
                .project_repo()
                .upsert_remote_temp_project(
                    workspace.project_id,
                    &workspace.root,
                    &project_name,
                    profile_id,
                )
                .await?
        } else {
            store
                .project_repo()
                .open_project_for_root(
                    workspace.project_id,
                    &workspace.root,
                    &project_name,
                    match workspace.vcs {
                        crate::workspace::VcsKind::Git => "git",
                        crate::workspace::VcsKind::None => "none",
                    },
                )
                .await?
        };
        workspace.project_id = project.id;

        let process_runtime = if let Some(process_runtime) = process_runtime {
            process_runtime
        } else {
            Self::create_process_runtime(store.clone()).await?
        };
        // The store advertises the device runtime through a weak reference. Keep its
        // process owner alive in App so ordinary CLI/TUI turns can use the same Hub
        // authority as Desktop without creating a second device identity.
        let device_network = if let Some(existing) = store.device_network() {
            Some(existing)
        } else if config.device_network.configured() {
            let config_path = crate::config::loader::global_config_path()?;
            let remote_jobs = crate::remote_agent::RemoteJobService::new(process_runtime.clone())
                .map_err(|error| AppBootstrapError::Message(error.to_string()))?;
            let publish = crate::mcp_publish::PublishService::new(
                config_path.with_file_name("mcp-publish.json"),
                store.clone(),
                config.clone(),
            )
            .with_remote_jobs(remote_jobs.clone());
            Some(crate::device_network::DeviceNetworkService::new_for_config(
                config_path,
                store.clone(),
                config.clone(),
                remote_jobs,
                publish,
            ))
        } else {
            None
        };
        let session_event_hub = process_runtime.session_event_hub();
        let session_service = process_runtime.session_service();
        let agent_runtime = process_runtime.agent_runtime();
        let tool_services = ToolServices {
            edit_safety: EditSafety::default(),
            formatter: Formatter::new(config.format.clone()),
            change_tracker: ChangeTracker::default(),
            store: store.clone(),
            storage_paths: store.paths().clone(),
            truncator: ToolTruncator,
            mcp: Arc::new(crate::mcp::McpClient::new(config.mcp.clone())),
            skills: crate::skill::SkillsService::new(),
            managed_shells: process_runtime.managed_shells(),
        };
        let registry = ToolRegistry::core_agent_for_config(&config);
        let llm = Arc::new(OpenAiCompatClient::new(None));
        let agent_loop = AgentLoop::new(llm, registry, store.clone(), PromptBuilder, tool_services);
        let run_service = RunService::new(
            store.clone(),
            config.clone(),
            workspace.clone(),
            session_service.clone(),
            agent_loop,
            session_event_hub.clone(),
            agent_runtime.clone(),
        );
        let run_service = Arc::new(run_service);

        Ok(App {
            config,
            workspace,
            store,
            session_service,
            run_service,
            session_event_hub,
            resolved_run_session_id: None,
            process_runtime,
            device_network,
        })
    }
}

#[derive(Debug)]
struct RestoredRunSessionDirectory {
    directory: Utf8PathBuf,
    session_id: Option<SessionId>,
    project_root: Option<Utf8PathBuf>,
}

async fn restore_run_session_directory(
    start_dir: Utf8PathBuf,
    run_args: Option<&RunArgs>,
    store: &StoreBundle,
) -> Result<RestoredRunSessionDirectory, AppBootstrapError> {
    let Some(run_args) = run_args else {
        return Ok(RestoredRunSessionDirectory {
            directory: start_dir,
            session_id: None,
            project_root: None,
        });
    };
    let session = if let Some(session_id) = run_args.session_id {
        Some(
            store
                .session_repo()
                .get_session(session_id)
                .await
                .map_err(AppBootstrapError::from)?,
        )
    } else if run_args.continue_last {
        let mut workspace = WorkspaceDiscovery::discover(&start_dir, &ResolvedConfig::default())?;
        if let Some(project) = store.project_repo().project_for_root(&workspace.root)? {
            workspace.project_id = project.id;
        }
        store
            .session_repo()
            .latest_session(workspace.project_id)
            .await?
    } else {
        None
    };
    let Some(session) = session else {
        return Ok(RestoredRunSessionDirectory {
            directory: start_dir,
            session_id: None,
            project_root: None,
        });
    };
    let project = store.project_repo().get_project(session.project_id).await?;
    let directory = crate::session::service::normalize_stored_session_cwd_for_project(
        &project.root_path,
        session.project_id,
        &project.vcs_kind,
        &session.cwd,
    )
    .map_err(|error| AppBootstrapError::Message(error.to_string()))?;
    Ok(RestoredRunSessionDirectory {
        directory,
        session_id: Some(session.id),
        project_root: Some(project.root_path),
    })
}

fn command_directory(command: &CliCommand) -> Result<camino::Utf8PathBuf, AppBootstrapError> {
    let current =
        std::env::current_dir().map_err(|error| AppBootstrapError::Message(error.to_string()))?;
    let current = Utf8PathBuf::from_path_buf(current).map_err(|_| {
        AppBootstrapError::Message("current directory is not valid UTF-8".to_string())
    })?;
    Ok(match command {
        CliCommand::Run(args) => args.directory.clone().unwrap_or(current),
        CliCommand::SessionList(args) => args.directory.clone().unwrap_or(current),
        CliCommand::SessionLoaded(args) => args.directory.clone().unwrap_or(current),
        CliCommand::SessionSearch(args) => args.directory.clone().unwrap_or(current),
        CliCommand::SessionSteer(args) => args.directory.clone().unwrap_or(current),
        CliCommand::Tui(args) => args.directory.clone().unwrap_or(current),
        CliCommand::Desktop(args) => {
            if let Some(directory) = args.directory.clone() {
                directory
            } else {
                default_desktop_workspace_directory()?.unwrap_or(current)
            }
        }
        CliCommand::SessionArchive(_)
        | CliCommand::SessionSettings(_)
        | CliCommand::SessionTitle(_)
        | CliCommand::SessionInterrupt(_)
        | CliCommand::SessionGoalGet(_)
        | CliCommand::SessionGoalSet(_)
        | CliCommand::SessionGoalClear(_)
        | CliCommand::SessionShow(_)
        | CliCommand::SessionHistory(_)
        | CliCommand::SessionRead(_)
        | CliCommand::SessionRejoin(_)
        | CliCommand::SessionRollback(_)
        | CliCommand::SessionFork(_)
        | CliCommand::SessionEvents(_)
        | CliCommand::SessionTurns(_) => current,
        CliCommand::ReplayRun(_)
        | CliCommand::ReplayReport(_)
        | CliCommand::ModelAvailability(_)
        | CliCommand::SchemaExport(_)
        | CliCommand::ContractSnapshot(_) => current,
    })
}

fn default_desktop_workspace_directory() -> Result<Option<Utf8PathBuf>, AppBootstrapError> {
    let Some(path) = StoragePaths::discover()
        .ok()
        .map(|paths| paths.data_dir.join("quick-chat-workspace"))
    else {
        return Ok(None);
    };
    std::fs::create_dir_all(path.as_std_path())?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{
        HarnessEventKind, HarnessEventStore, HarnessRunStatus, HarnessRunStore,
        NativeHarnessRecorder,
    };
    use crate::protocol::{
        ProtocolEventStore, RuntimeEvent, RuntimeEventId, RuntimeEventMsg, TurnId,
        TurnTerminalOutcome,
    };
    use crate::session::{
        DurableTurnTerminal, NewSession, RunEvent, SessionProviderConnection, SessionSelector,
        SessionStartRequest, SessionStatus,
    };

    #[test]
    fn custom_global_config_filename_keeps_unreleased_publication_visible_after_reset() {
        let parent = Utf8Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("project_sandbox/local-resource-retirement/custom-config");
        std::fs::create_dir_all(&parent).unwrap();
        let temporary = tempfile::tempdir_in(parent).unwrap();
        let root = Utf8Path::from_path(temporary.path()).unwrap();
        let config = root.join("config/chosen-models.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::create_dir(root.join("workspace")).unwrap();
        std::fs::create_dir(root.join("resource-policy")).unwrap();
        std::fs::write(&config, "").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "app::bootstrap::tests::custom_config_file_retirement_projection_probe",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("MOYAI_CONFIG_PATH", &config)
            .env("MOYAI_DATA_DIR", root.join("data"))
            .env("MOYAI_TEST_RESOURCE_REGISTRY", root.join("resource-policy"))
            .env(
                "MOYAI_CUSTOM_CONFIG_PROBE_WORKSPACE",
                root.join("workspace"),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    #[ignore = "Dedicated child: isolate an explicitly selected config filename and resource policy"]
    async fn custom_config_file_retirement_projection_probe() {
        use crate::runtime::resource_admission::{PublishedRoot, set_test_registry};
        let config_path = crate::config::loader::global_config_path().unwrap();
        let policy = Utf8PathBuf::from(std::env::var("MOYAI_TEST_RESOURCE_REGISTRY").unwrap());
        set_test_registry(policy.clone());
        let workspace =
            Utf8PathBuf::from(std::env::var("MOYAI_CUSTOM_CONFIG_PROBE_WORKSPACE").unwrap());
        let paths = StoragePaths::discover().unwrap();
        let sqlite = SqliteStore::open(&paths).unwrap();
        sqlite.migrate().unwrap();
        let store = StoreBundle::new(sqlite);
        let process = AppBootstrap::create_process_runtime(store).await.unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let mut config = ResolvedConfig::default();
        config.device_network = crate::device_network::SharedHubConfig {
            hub_url: "https://127.0.0.1:1".into(),
            ca_certificate_pem: params.self_signed(&key).unwrap().pem(),
        };
        let app =
            AppBootstrap::rebuild_for_directory_as_workspace_root_with_process_runtime_and_config(
                &workspace, process, config,
            )
            .await
            .unwrap();
        let network = app.device_network.as_ref().unwrap();
        let mut reset = crate::device_network::reset::ResetState::default();
        reset.retire(Some("retired-hub"), Some("retired-device"));
        reset.pending = false;
        reset
            .save(&config_path.with_file_name("device-network"))
            .unwrap();
        let entry = PublishedRoot {
            hub_id: "retired-hub".into(),
            device_id: "retired-device".into(),
            environment_id: String::new(),
            directory: Utf8PathBuf::new(),
            config_path,
            scope: crate::runner::shared::ResourceScope::Device,
            operator_sid: crate::runtime::resource_admission::operator_sid().unwrap(),
        };
        let policy_file = policy.join("registry.json");
        let before_policy = serde_json::to_vec(&vec![entry]).unwrap();
        std::fs::write(&policy_file, &before_policy).unwrap();
        let before = network.projection_now();
        let after = network
            .reset_local(&before.revision, &before.generation, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(after.error.as_deref(), Some("reset_execution_unconfirmed"));
        assert_eq!(before.error.as_deref(), Some("reset_execution_unconfirmed"));
        assert_eq!(
            network.projection_now().error.as_deref(),
            Some("reset_execution_unconfirmed")
        );
        assert_eq!(std::fs::read(policy_file).unwrap(), before_policy);
        network.shutdown().await;
    }

    #[tokio::test]
    async fn rebuilt_app_keeps_existing_device_runtime_alive_for_non_desktop_tools() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let paths = StoragePaths {
            data_dir: root.join("data"),
            database_path: root.join("data/store.sqlite3"),
            truncation_dir: root.join("data/output"),
        };
        let sqlite = SqliteStore::open(&paths).unwrap();
        sqlite.migrate().unwrap();
        let store = StoreBundle::new(sqlite);
        let process = AppBootstrap::create_process_runtime(store.clone())
            .await
            .unwrap();
        let jobs = crate::remote_agent::RemoteJobService::new(process.clone()).unwrap();
        let publish = crate::mcp_publish::PublishService::new(
            root.join("config/publish.json"),
            store.clone(),
            ResolvedConfig::default(),
        );
        let network = crate::device_network::DeviceNetworkService::new(
            root.join("config/device-network"),
            store.clone(),
            ResolvedConfig::default(),
            jobs,
            publish,
        );
        let app =
            AppBootstrap::rebuild_for_directory_as_workspace_root_with_process_runtime_and_config(
                &workspace,
                process,
                ResolvedConfig::default(),
            )
            .await
            .unwrap();
        drop(network);
        assert!(app.device_network.is_some());
        assert!(app.store.device_network().is_some());
    }

    #[tokio::test]
    async fn cli_run_session_restores_its_nested_workspace_directory_before_bootstrap() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project_root =
            Utf8PathBuf::from_path_buf(temp.path().join("aaa")).expect("utf8 project root");
        let selected = project_root.join("bbb");
        std::fs::create_dir_all(project_root.join(".git")).expect("git marker");
        std::fs::create_dir_all(&selected).expect("selected directory");
        let data_dir = Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8 data");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        };
        let sqlite = SqliteStore::open(&paths).expect("sqlite");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let workspace = WorkspaceDiscovery::discover(&selected, &ResolvedConfig::default())
            .expect("nested workspace");
        store
            .project_repo()
            .upsert_project(workspace.project_id, &workspace.root, "aaa", "git")
            .await
            .expect("project");
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id: workspace.project_id,
                title: "nested CLI session".to_string(),
                cwd: selected.clone(),
                model: "test-model".to_string(),
                base_url: "http://127.0.0.1:1234/v1".to_string(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("session");
        let args = RunArgs {
            prompt: Some("continue".to_string()),
            session_id: Some(session.id),
            continue_last: false,
            title: None,
            directory: Some(project_root.clone()),
            model_override: None,
            provider_connection_override: Default::default(),
            output_mode: crate::cli::OutputMode::Human,
            show_reasoning_summary: false,
            review_uncommitted: false,
            review_branch: None,
            active_file: None,
            open_tabs: Vec::new(),
            visible_files: Vec::new(),
            image_paths: Vec::new(),
        };

        for initialize_git in [false, true] {
            if initialize_git {
                std::fs::create_dir_all(selected.join(".git")).expect("new nested git marker");
                assert_ne!(
                    WorkspaceDiscovery::discover(&selected, &ResolvedConfig::default())
                        .expect("new discovery")
                        .project_id,
                    session.project_id,
                    "new discovery identifies the new repository independently"
                );
            }
            let restored = restore_run_session_directory(project_root.clone(), Some(&args), &store)
                .await
                .expect("restored directory");
            let app = AppBootstrap::build_with_store_with_root_mode(
                &restored.directory,
                Some(&args),
                store.clone(),
                WorkspaceRootMode::Stored(restored.project_root.clone().expect("stored root")),
            )
            .await
            .expect("restored CLI app");

            assert_eq!(restored.directory, selected);
            assert_eq!(restored.session_id, Some(session.id));
            assert_eq!(app.workspace.project_id, session.project_id);
            assert_eq!(app.workspace.root, project_root);
            assert_eq!(app.workspace.cwd, selected);
            assert_eq!(app.workspace.authority_root(), selected);

            let projected = app
                .session_service
                .get_session(session.id)
                .await
                .expect("session");
            let reopened = AppBootstrap::rebuild_for_session_with_process_runtime(
                &projected,
                app.process_runtime.clone(),
            )
            .await
            .expect("reopened Desktop/TUI app");
            let resumed = reopened
                .session_service
                .start_or_resume(
                    SessionStartRequest {
                        selector: SessionSelector::ById(session.id),
                        title: None,
                        cwd: selected.clone(),
                        model: session.model.clone(),
                        base_url: session.base_url.clone(),
                        access_mode: session.access_mode,
                        provider_connection: None,
                    },
                    reopened.workspace.clone(),
                )
                .await
                .expect("resume the same session");
            assert_eq!(resumed.session.id, session.id);
            assert_eq!(resumed.session.project_id, session.project_id);
            assert_eq!(resumed.workspace.root, project_root);
            assert_eq!(resumed.workspace.authority_root(), selected);
            assert!(
                crate::workspace::PathGuard::require_path(
                    &resumed.workspace,
                    &project_root,
                    crate::workspace::AccessKind::Read,
                )
                .is_err(),
                "restoring a session must not grant access to its parent project"
            );
        }
    }

    #[tokio::test]
    async fn bootstrap_and_cli_continue_last_reuse_a_saved_root_identity_after_its_path_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let workspace_root = root.join("new-workspace");
        // CLI continues from its discovered project. Pin this fixture's Git
        // root so a repository containing the test TEMP cannot own it instead.
        std::fs::create_dir_all(workspace_root.join(".git")).unwrap();
        let discovered =
            WorkspaceDiscovery::discover(&workspace_root, &ResolvedConfig::default()).unwrap();
        assert!(crate::workspace::PathGuard::same_path_identity(
            &discovered.root,
            &workspace_root
        ));
        let data = root.join("data");
        let paths = StoragePaths {
            database_path: data.join("moyai.sqlite3"),
            truncation_dir: data.join("truncation"),
            data_dir: data,
        };
        let sqlite = SqliteStore::open(&paths).unwrap();
        sqlite.migrate().unwrap();
        let store = StoreBundle::new(sqlite);
        let canonical_id =
            crate::session::ProjectId::from_stable_input(root.join("old-workspace").as_str());
        store
            .project_repo()
            .upsert_project(canonical_id, &workspace_root, "saved", "git")
            .await
            .unwrap();
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id: canonical_id,
                title: "saved chat".into(),
                cwd: workspace_root.clone(),
                model: "model".into(),
                base_url: "http://127.0.0.1:1234".into(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .unwrap();
        let args = RunArgs {
            prompt: None,
            session_id: None,
            continue_last: true,
            title: None,
            directory: Some(workspace_root.clone()),
            model_override: None,
            provider_connection_override: Default::default(),
            output_mode: crate::cli::OutputMode::Human,
            show_reasoning_summary: false,
            review_uncommitted: false,
            review_branch: None,
            active_file: None,
            open_tabs: Vec::new(),
            visible_files: Vec::new(),
            image_paths: Vec::new(),
        };
        let restored = restore_run_session_directory(workspace_root.clone(), Some(&args), &store)
            .await
            .unwrap();
        assert_eq!(restored.session_id, Some(session.id));
        assert_eq!(restored.project_root, Some(workspace_root.clone()));
        assert_eq!(restored.directory, workspace_root);
        let process = AppBootstrap::create_process_runtime(store.clone())
            .await
            .unwrap();
        for mode in [
            WorkspaceRootMode::Discover,
            WorkspaceRootMode::FixedToStart,
            WorkspaceRootMode::Stored(workspace_root.clone()),
        ] {
            let app = AppBootstrap::build_with_resolved_config(
                &workspace_root,
                store.clone(),
                mode,
                ResolvedConfig::default(),
                Some(process.clone()),
            )
            .await
            .unwrap();
            assert_eq!(app.workspace.project_id, canonical_id);
            assert_eq!(
                app.session_service
                    .resolve_session_for_workspace(&SessionSelector::Latest, &app.workspace)
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                session.id
            );
        }
        assert_eq!(
            store.project_repo().list_projects(10).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn cli_continue_last_pins_the_exact_nested_session_selected_before_bootstrap() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project_root =
            Utf8PathBuf::from_path_buf(temp.path().join("aaa")).expect("utf8 project root");
        let first_cwd = project_root.join("bbb");
        let latest_cwd = project_root.join("ccc");
        std::fs::create_dir_all(project_root.join(".git")).expect("git marker");
        std::fs::create_dir_all(&first_cwd).expect("first cwd");
        std::fs::create_dir_all(&latest_cwd).expect("latest cwd");
        let data_dir = Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8 data");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        };
        let sqlite = SqliteStore::open(&paths).expect("sqlite");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let workspace = WorkspaceDiscovery::discover(&first_cwd, &ResolvedConfig::default())
            .expect("workspace");
        store
            .project_repo()
            .upsert_project(workspace.project_id, &workspace.root, "aaa", "git")
            .await
            .expect("project");
        let first = store
            .session_repo()
            .create_session(NewSession {
                project_id: workspace.project_id,
                title: "first".to_string(),
                cwd: first_cwd,
                model: "test-model".to_string(),
                base_url: "http://127.0.0.1:1234/v1".to_string(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("first session");
        let latest = store
            .session_repo()
            .create_session(NewSession {
                project_id: workspace.project_id,
                title: "latest".to_string(),
                cwd: latest_cwd.clone(),
                model: "test-model".to_string(),
                base_url: "http://127.0.0.1:1234/v1".to_string(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("latest session");
        store
            .session_repo()
            .update_session_settings(
                latest.id,
                &crate::session::SessionSettingsPatch {
                    model: Some("latest-model".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("make latest deterministic");
        let args = RunArgs {
            prompt: Some("continue".to_string()),
            session_id: None,
            continue_last: true,
            title: None,
            directory: Some(project_root.clone()),
            model_override: None,
            provider_connection_override: Default::default(),
            output_mode: crate::cli::OutputMode::Human,
            show_reasoning_summary: false,
            review_uncommitted: false,
            review_branch: None,
            active_file: None,
            open_tabs: Vec::new(),
            visible_files: Vec::new(),
            image_paths: Vec::new(),
        };

        std::fs::create_dir_all(latest_cwd.join(".git")).expect("new nested git marker");
        let restored = restore_run_session_directory(project_root.clone(), Some(&args), &store)
            .await
            .expect("restored latest session");

        assert_ne!(restored.session_id, Some(first.id));
        assert_eq!(restored.session_id, Some(latest.id));
        assert_eq!(restored.directory, latest_cwd);
        assert_eq!(restored.project_root, Some(project_root));
    }

    #[tokio::test]
    async fn cli_continue_last_rejects_a_session_cwd_from_another_project() {
        let temp = tempfile::tempdir().expect("tempdir");
        let first_root =
            Utf8PathBuf::from_path_buf(temp.path().join("first")).expect("utf8 first root");
        let second_root =
            Utf8PathBuf::from_path_buf(temp.path().join("second")).expect("utf8 second root");
        std::fs::create_dir_all(first_root.join(".git")).expect("first git marker");
        std::fs::create_dir_all(second_root.join(".git")).expect("second git marker");
        let data_dir = Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8 data");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        };
        let sqlite = SqliteStore::open(&paths).expect("sqlite");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let first = WorkspaceDiscovery::discover(&first_root, &ResolvedConfig::default())
            .expect("first workspace");
        let second = WorkspaceDiscovery::discover(&second_root, &ResolvedConfig::default())
            .expect("second workspace");
        for (workspace, name) in [(&first, "first"), (&second, "second")] {
            store
                .project_repo()
                .upsert_project(workspace.project_id, &workspace.root, name, "git")
                .await
                .expect("project");
        }
        store
            .session_repo()
            .create_session(NewSession {
                project_id: first.project_id,
                title: "invalid first-project cwd".to_string(),
                cwd: second_root.clone(),
                model: "test-model".to_string(),
                base_url: "http://127.0.0.1:1234/v1".to_string(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("legacy invalid session");
        store
            .session_repo()
            .create_session(NewSession {
                project_id: second.project_id,
                title: "second project latest".to_string(),
                cwd: second_root,
                model: "test-model".to_string(),
                base_url: "http://127.0.0.1:1234/v1".to_string(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("second project session");
        let args = RunArgs {
            prompt: Some("continue".to_string()),
            session_id: None,
            continue_last: true,
            title: None,
            directory: Some(first_root.clone()),
            model_override: None,
            provider_connection_override: Default::default(),
            output_mode: crate::cli::OutputMode::Human,
            show_reasoning_summary: false,
            review_uncommitted: false,
            review_branch: None,
            active_file: None,
            open_tabs: Vec::new(),
            visible_files: Vec::new(),
            image_paths: Vec::new(),
        };

        let error = restore_run_session_directory(first_root, Some(&args), &store)
            .await
            .err()
            .expect("cross-project cwd must fail before bootstrap");

        assert!(error.to_string().contains("outside stored project root"));
    }

    #[tokio::test]
    async fn fixed_non_git_session_under_parent_git_restores_its_stored_project_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let outer = Utf8PathBuf::from_path_buf(temp.path().join("aaa")).expect("utf8 outer");
        let data_dir = outer.join("data");
        let quick_chat = data_dir.join("quick-chat-workspace");
        std::fs::create_dir_all(outer.join(".git")).expect("parent git marker");
        std::fs::create_dir_all(&quick_chat).expect("quick chat workspace");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        };
        let sqlite = SqliteStore::open(&paths).expect("sqlite");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let app = AppBootstrap::rebuild_for_directory_as_workspace_root_with_config(
            &quick_chat,
            store,
            ResolvedConfig::default(),
        )
        .await
        .expect("fixed quick-chat app");
        let project_id = app.workspace.project_id;
        let process_runtime = app.process_runtime.clone();
        let session = app
            .session_service
            .start_or_resume(
                SessionStartRequest {
                    selector: SessionSelector::New,
                    title: Some("quick chat".to_string()),
                    cwd: quick_chat.clone(),
                    model: app.config.model.model.clone(),
                    base_url: app.config.model.base_url.clone(),
                    access_mode: crate::config::AccessMode::AutoReview,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &app.config.model,
                    )),
                },
                app.workspace.clone(),
            )
            .await
            .expect("quick-chat session");
        let projected = app
            .session_service
            .get_session(session.session.id)
            .await
            .expect("quick-chat session projection");

        let restored =
            AppBootstrap::rebuild_for_session_with_process_runtime(&projected, process_runtime)
                .await
                .expect("restored quick-chat session");

        assert_eq!(restored.workspace.root, quick_chat);
        assert_eq!(restored.workspace.cwd, quick_chat);
        assert_eq!(restored.workspace.authority_root(), quick_chat.as_path());
        assert_eq!(restored.workspace.project_id, project_id);
        assert_eq!(restored.workspace.vcs, crate::workspace::VcsKind::None);
    }

    #[tokio::test]
    async fn workspace_rebuild_reuses_the_process_host_without_replaying_startup_recovery() {
        let temp = tempfile::tempdir().expect("tempdir");
        let first_workspace =
            Utf8PathBuf::from_path_buf(temp.path().join("workspace-a")).expect("utf8 workspace");
        let second_workspace =
            Utf8PathBuf::from_path_buf(temp.path().join("workspace-b")).expect("utf8 workspace");
        std::fs::create_dir_all(&first_workspace).expect("first workspace");
        std::fs::create_dir_all(&second_workspace).expect("second workspace");
        let data_dir = Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8 data");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        };
        let sqlite = SqliteStore::open(&paths).expect("sqlite");
        sqlite.migrate().expect("migrate");
        let config = ResolvedConfig::default();
        let first = AppBootstrap::rebuild_for_directory_as_workspace_root_with_config(
            &first_workspace,
            StoreBundle::new(sqlite),
            config.clone(),
        )
        .await
        .expect("initial process bootstrap");
        let process_runtime = first.process_runtime.clone();
        let original_agent_runtime = process_runtime.agent_runtime();
        let original_publisher = first.session_event_hub.publisher();
        let session = first
            .session_service
            .start_or_resume(
                SessionStartRequest {
                    selector: SessionSelector::New,
                    title: Some("live across workspace navigation".to_string()),
                    cwd: first.workspace.cwd.clone(),
                    model: first.config.model.model.clone(),
                    base_url: first.config.model.base_url.clone(),
                    access_mode: first.config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &first.config.model,
                    )),
                },
                first.workspace.clone(),
            )
            .await
            .expect("session");
        let turn_id = TurnId::new();
        first
            .store
            .session_repo()
            .admit_session_turn(session.session.id, turn_id)
            .await
            .expect("turn admission")
            .expect("admitted turn");

        let rebuilt =
            AppBootstrap::rebuild_for_directory_as_workspace_root_with_process_runtime_and_config(
                &second_workspace,
                process_runtime.clone(),
                config,
            )
            .await
            .expect("workspace rebuild");

        assert!(process_runtime.ptr_eq(&rebuilt.process_runtime));
        assert!(Arc::ptr_eq(
            &original_agent_runtime,
            &rebuilt.process_runtime.agent_runtime()
        ));
        assert!(
            !Arc::ptr_eq(&first.run_service, &rebuilt.run_service),
            "workspace-specific run services must not be reused"
        );
        assert_eq!(
            rebuilt
                .session_service
                .get_session(session.session.id)
                .await
                .expect("session after workspace rebuild")
                .status,
            SessionStatus::Running,
            "workspace navigation must not replay process-start stale-run recovery"
        );

        let mut subscriber = rebuilt.subscribe_session_runtime_events(session.session.id);
        let live_event = RuntimeEvent {
            id: RuntimeEventId::new(),
            session_id: session.session.id,
            turn_id,
            sequence_no: 1,
            created_at_ms: crate::runtime::SystemClock::now_ms(),
            msg: RuntimeEventMsg::Warning {
                message: "published by the pre-navigation owner".to_string(),
            },
        };
        original_publisher
            .publish(live_event.clone())
            .expect("publish through original hub handle");
        drop(first);
        let observed = tokio::time::timeout(std::time::Duration::from_secs(1), subscriber.recv())
            .await
            .expect("same-hub event observation timeout")
            .expect("same-hub event observation");
        assert_eq!(observed.id, live_event.id);
    }

    #[tokio::test]
    async fn shared_bootstrap_recovers_stale_running_sessions_without_surface_hook() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace_root =
            Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 workspace");
        std::fs::create_dir_all(&workspace_root).expect("workspace");
        let data_dir = Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8 data");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        };
        let sqlite = SqliteStore::open(&paths).expect("sqlite");
        sqlite.migrate().expect("migrate");
        let first = AppBootstrap::rebuild_for_directory_as_workspace_root_with_config(
            &workspace_root,
            StoreBundle::new(sqlite),
            ResolvedConfig::default(),
        )
        .await
        .expect("first bootstrap");
        let session = first
            .session_service
            .start_or_resume(
                SessionStartRequest {
                    selector: SessionSelector::New,
                    title: Some("crashed run".to_string()),
                    cwd: first.workspace.cwd.clone(),
                    model: first.config.model.model.clone(),
                    base_url: first.config.model.base_url.clone(),
                    access_mode: first.config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &first.config.model,
                    )),
                },
                first.workspace.clone(),
            )
            .await
            .expect("session");
        first
            .store
            .session_repo()
            .admit_session_turn(session.session.id, TurnId::new())
            .await
            .expect("admission")
            .expect("admitted turn");
        let session_id = session.session.id;
        drop(first);

        let reopened = SqliteStore::open(&paths).expect("reopened sqlite");
        reopened.migrate().expect("reopened migration");
        let rebuilt = AppBootstrap::rebuild_for_directory_as_workspace_root_with_config(
            &workspace_root,
            StoreBundle::new(reopened),
            ResolvedConfig::default(),
        )
        .await
        .expect("shared bootstrap recovery");

        assert_eq!(
            rebuilt
                .session_service
                .get_session(session_id)
                .await
                .expect("recovered session")
                .status,
            SessionStatus::Failed
        );
    }

    #[tokio::test]
    async fn startup_reconciles_a_previously_committed_terminal_into_harness_exactly_once() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace_root =
            Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 workspace");
        std::fs::create_dir_all(&workspace_root).expect("workspace");
        let data_dir = Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8 data");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        };
        let sqlite = SqliteStore::open(&paths).expect("sqlite");
        sqlite.migrate().expect("migrate");
        let first = AppBootstrap::rebuild_for_directory_as_workspace_root_with_config(
            &workspace_root,
            StoreBundle::new(sqlite),
            ResolvedConfig::default(),
        )
        .await
        .expect("first bootstrap");
        let session = first
            .session_service
            .start_or_resume(
                SessionStartRequest {
                    selector: SessionSelector::New,
                    title: Some("terminal committed before observer projection".to_string()),
                    cwd: first.workspace.cwd.clone(),
                    model: first.config.model.model.clone(),
                    base_url: first.config.model.base_url.clone(),
                    access_mode: first.config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &first.config.model,
                    )),
                },
                first.workspace.clone(),
            )
            .await
            .expect("session");
        let turn_id = TurnId::new();
        first
            .store
            .session_repo()
            .admit_session_turn(session.session.id, turn_id)
            .await
            .expect("admission")
            .expect("admitted turn");
        let recorder = NativeHarnessRecorder::start_harness_only_for_turn(
            &first.store,
            Some(session.session.id),
            first.workspace.root.clone(),
            turn_id,
        )
        .expect("mapped native harness");
        let run_id = recorder.run_id();
        let target = first
            .store
            .session_repo()
            .captured_running_terminal_target(session.session.id)
            .await
            .expect("capture terminal target")
            .expect("running terminal target");
        assert!(
            first
                .store
                .session_repo()
                .terminalize_captured_running_session_with_protocol_event(
                    session.session.id,
                    &RunEvent::TurnTerminal {
                        session_id: session.session.id,
                        terminal: Box::new(DurableTurnTerminal {
                            outcome: TurnTerminalOutcome::Completed,
                            final_response_id: None,
                            tool_call_count: 7,
                            failed_tool_count: 1,
                            change_count: 3,
                            metrics: Default::default(),
                        }),
                    },
                    target,
                )
                .await
                .expect("commit terminal without process-local projection")
        );
        let canonical_terminal = first
            .store
            .protocol_event_store()
            .list_runtime_events(session.session.id, turn_id)
            .expect("canonical runtime events")
            .into_iter()
            .find(|event| matches!(event.msg, RuntimeEventMsg::TurnTerminal { .. }))
            .expect("canonical terminal");
        let started = first
            .store
            .harness_run_store()
            .get_run(run_id)
            .expect("started harness lookup")
            .expect("started harness");
        assert_eq!(started.status, HarnessRunStatus::Started);
        assert!(started.completed_at_ms.is_none());
        assert!(started.canonical_terminal_runtime_event_id.is_none());
        assert!(
            first
                .store
                .harness_event_store()
                .list_events(run_id)
                .expect("pre-reconciliation events")
                .iter()
                .all(|event| event.kind != HarnessEventKind::RunTerminalized)
        );
        drop(recorder);
        drop(first);

        let reopened = SqliteStore::open(&paths).expect("reopened sqlite");
        reopened.migrate().expect("reopened migration");
        let rebuilt = AppBootstrap::rebuild_for_directory_as_workspace_root_with_config(
            &workspace_root,
            StoreBundle::new(reopened),
            ResolvedConfig::default(),
        )
        .await
        .expect("startup terminal reconciliation");
        let projected = rebuilt
            .store
            .harness_run_store()
            .get_run(run_id)
            .expect("projected harness lookup")
            .expect("projected harness");
        assert_eq!(projected.status, HarnessRunStatus::Pass);
        assert_eq!(
            projected.canonical_terminal_runtime_event_id,
            Some(canonical_terminal.id)
        );
        assert_eq!(
            projected.completed_at_ms,
            Some(canonical_terminal.created_at_ms)
        );
        let terminal_events = rebuilt
            .store
            .harness_event_store()
            .list_events(run_id)
            .expect("projected terminal evidence")
            .into_iter()
            .filter(|event| event.kind == HarnessEventKind::RunTerminalized)
            .collect::<Vec<_>>();
        assert_eq!(terminal_events.len(), 1);
        let RuntimeEventMsg::TurnTerminal { terminal } = &canonical_terminal.msg else {
            panic!("canonical event must be terminal");
        };
        assert_eq!(
            terminal_events[0].payload,
            crate::harness::HarnessEventPayload::generic(
                serde_json::to_value(RunEvent::TurnTerminal {
                    session_id: session.session.id,
                    terminal: terminal.clone(),
                })
                .expect("canonical terminal harness payload")
            )
        );
        drop(rebuilt);

        let reopened_again = SqliteStore::open(&paths).expect("second reopened sqlite");
        reopened_again.migrate().expect("second reopened migration");
        let rebuilt_again = AppBootstrap::rebuild_for_directory_as_workspace_root_with_config(
            &workspace_root,
            StoreBundle::new(reopened_again),
            ResolvedConfig::default(),
        )
        .await
        .expect("idempotent startup reconciliation");
        assert_eq!(
            rebuilt_again
                .store
                .harness_event_store()
                .list_events(run_id)
                .expect("replayed terminal evidence")
                .into_iter()
                .filter(|event| event.kind == HarnessEventKind::RunTerminalized)
                .count(),
            1,
            "reopening again must not duplicate canonical terminal evidence"
        );
    }
}
