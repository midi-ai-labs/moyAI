use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;

use camino::Utf8PathBuf;
use moyai::app::{
    AppBootstrap, AppCommand, AppCommandOutcome, ReviewRequest, RunConfigInput, RunRequest,
    SessionArchiveRequest, SessionEventsRequest, SessionForkRequest, SessionGoalClearRequest,
    SessionGoalGetRequest, SessionGoalSetRequest, SessionHistoryRequest, SessionInterruptRequest,
    SessionListRequest, SessionLoadedRequest, SessionReadRequest, SessionRejoinRequest,
    SessionRollbackRequest, SessionSearchRequest, SessionSettingsUpdateRequest, SessionShowRequest,
    SessionSteerRequest, SessionTitleUpdateRequest, SessionTurnsRequest,
};
use moyai::cli::parse::parse as parse_cli;
use moyai::cli::{
    CliCommand, EventRenderer, HumanRenderer, JsonRenderer, ModelAvailabilityArgs, OutputMode,
    ProviderConnectionOverrideArgs, RunArgs, SharedConfirmationPrompt, StdConfirmationPrompt,
};
use moyai::config::{ConfigLoader, ProviderMetadataMode, ProviderProfile, ShellFamily};
#[cfg(feature = "tauri-desktop")]
use moyai::desktop;
use moyai::harness::artifact::hash_file;
use moyai::harness::{
    ArtifactStore, ContractId, ContractKind, ContractRecord, ContractStore, GateResultStore,
    HarnessEventStore, HarnessRunId, HarnessRunRecord, HarnessRunStatus, HarnessRunStore,
    ReplayExecution, ReplayMode, ReplayProfile, ReplayReportStore, ReplayStatus,
};
use moyai::protocol::TurnInterruptionCause;
use moyai::runtime::SystemClock;
use moyai::session::{
    ActiveTurnExpectation, EditorContext, SessionProviderConnection, SessionStatus,
};
use moyai::storage::{SqliteStore, StoragePaths};
use moyai::tui;
use tempfile::NamedTempFile;

const WORKER_STACK_BYTES: usize = 16 * 1024 * 1024;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, message)) => {
            eprintln!("{message}");
            ExitCode::from(code)
        }
    }
}

fn run() -> Result<(), (u8, String)> {
    let command = parse_cli().map_err(|error| (2, error.to_string()))?;
    let default_profile = match &command {
        CliCommand::SchemaExport(_) | CliCommand::ContractSnapshot(_) => false,
        CliCommand::ReplayRun(args) => args.data_dir.is_none(),
        CliCommand::ReplayReport(args) => args.data_dir.is_none(),
        _ => true,
    };
    if default_profile {
        moyai::user_data::prepare_default_profile().map_err(|error| (3, error))?;
    }
    let command = hydrate_run_prompt(command).map_err(|error| (2, error))?;
    match command {
        CliCommand::Run(_)
        | CliCommand::SessionArchive(_)
        | CliCommand::SessionList(_)
        | CliCommand::SessionLoaded(_)
        | CliCommand::SessionSearch(_)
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
        | CliCommand::SessionTurns(_)
        | CliCommand::SessionEvents(_)
        | CliCommand::SessionSteer(_)
        | CliCommand::ReplayRun(_)
        | CliCommand::ReplayReport(_)
        | CliCommand::ModelAvailability(_)
        | CliCommand::SchemaExport(_)
        | CliCommand::ContractSnapshot(_) => run_with_large_stack(command),
        CliCommand::Desktop(_) => run_desktop_command(command),
        CliCommand::Tui(_) => run_on_current_thread(command),
    }
}

fn run_desktop_command(command: CliCommand) -> Result<(), (u8, String)> {
    #[cfg(feature = "tauri-desktop")]
    {
        let CliCommand::Desktop(args) = command else {
            return Err((
                2,
                "desktop launcher received a non-desktop command".to_string(),
            ));
        };
        run_desktop_on_current_thread(args)
    }
    #[cfg(not(feature = "tauri-desktop"))]
    {
        let _ = command;
        Err((
            2,
            "desktop command requires the tauri-desktop feature".to_string(),
        ))
    }
}

#[cfg(feature = "tauri-desktop")]
fn run_desktop_on_current_thread(args: moyai::cli::parse::DesktopArgs) -> Result<(), (u8, String)> {
    let Some(_desktop_instance) =
        desktop::DesktopInstanceGuard::acquire_or_notify().map_err(|error| (4, error))?
    else {
        println!("moyAI Desktop is already running; showing the existing window.");
        return Ok(());
    };
    let _sandbox_broker = moyai::sandbox_broker::start().map_err(|error| {
        let _ = rfd::MessageDialog::new()
            .set_title("moyAI")
            .set_description(&error)
            .set_level(rfd::MessageLevel::Error)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
        (4, error)
    })?;
    let command = CliCommand::Desktop(args.clone());
    let global_config_existed_at_launch = moyai::config::loader::global_config_path()
        .map(|path| path.exists())
        .unwrap_or(false);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| (4, format!("failed to build desktop runtime: {error}")))?;
    runtime.block_on(async move {
        let app = AppBootstrap::build(&command)
            .await
            .map_err(|error| (3, error.to_string()))?;
        desktop::run(
            app,
            desktop::DesktopArgs {
                directory: args.directory,
                session_id: args.session_id,
                continue_last: args.continue_last,
                global_config_existed_at_launch,
            },
        )
        .await
        .map_err(|error| (4, error.to_string()))
    })
}

fn run_with_large_stack(command: CliCommand) -> Result<(), (u8, String)> {
    let join_handle = std::thread::Builder::new()
        .name("moyai-worker".to_string())
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || run_on_current_thread(command))
        .map_err(|error| (4, format!("failed to spawn worker thread: {error}")))?;
    match join_handle.join() {
        Ok(result) => result,
        Err(_) => Err((4, "worker thread panicked".to_string())),
    }
}

fn run_on_current_thread(command: CliCommand) -> Result<(), (u8, String)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| (4, format!("failed to build runtime: {error}")))?;
    runtime.block_on(run_command(command))
}

async fn run_command(command: CliCommand) -> Result<(), (u8, String)> {
    if run_harness_command(&command).map_err(|error| (4, error))? {
        return Ok(());
    }
    if let CliCommand::ModelAvailability(args) = command.clone() {
        return run_model_availability_command(args).await;
    }
    if matches!(command, CliCommand::Desktop(_)) {
        return Err((
            4,
            "desktop commands must use the guarded desktop launcher".to_string(),
        ));
    }
    let app = AppBootstrap::build(&command)
        .await
        .map_err(|error| (3, error.to_string()))?;
    let _sandbox_broker = if matches!(&command, CliCommand::Run(_) | CliCommand::Tui(_)) {
        Some(moyai::sandbox_broker::start().map_err(|error| (4, error))?)
    } else {
        None
    };
    let shutdown_owner = app.clone();
    let result = run_loaded_command(command, app).await;
    shutdown_owner.shutdown_managed_shells().await;
    result
}

async fn run_loaded_command(command: CliCommand, app: moyai::app::App) -> Result<(), (u8, String)> {
    if let CliCommand::Tui(args) = command.clone() {
        tui::run(app, args)
            .await
            .map_err(|error| (4, error.to_string()))?;
        return Ok(());
    }
    let expects_turn = matches!(&command, CliCommand::Run(_));
    if expects_turn
        && let Some(notice) = app
            .take_access_mode_notice()
            .map_err(|e| (4, e.to_string()))?
    {
        eprintln!("{notice}");
    }
    let mutation_session_id = match &command {
        CliCommand::Run(args) => app.resolved_run_session_id().or(args.session_id),
        CliCommand::SessionSteer(args) => Some(args.session_id),
        CliCommand::SessionInterrupt(args) => Some(args.session_id),
        CliCommand::SessionGoalSet(args) => Some(args.session_id),
        CliCommand::SessionGoalClear(args) => Some(args.session_id),
        _ => None,
    };
    let expected_active_turn = match mutation_session_id {
        Some(session_id) => app
            .session_service
            .active_turn_expectation_for_session(session_id)
            .await
            .map_err(|error| (4, error.to_string()))?
            .ok_or_else(|| (4, format!("session {session_id} was not found")))?,
        None => ActiveTurnExpectation::initial_idle(),
    };
    let mut app_command =
        to_app_command(&command, &app, expected_active_turn).map_err(|error| (4, error))?;
    let root_run_control = match &app_command {
        AppCommand::Run(request) => Some(request.run_control.clone()),
        _ => None,
    };
    let mut prompt = match root_run_control {
        Some(root_run_control) => {
            SharedConfirmationPrompt::new_with_root_control(StdConfirmationPrompt, root_run_control)
        }
        None => SharedConfirmationPrompt::new(StdConfirmationPrompt),
    };
    if let AppCommand::Run(request) = &mut app_command {
        request.agent_confirmation = Some(prompt.clone());
    }
    install_cli_interrupt_handler(&app_command, Arc::clone(&app.run_service));
    let output_mode = command_output_mode(&command);
    let mut renderer = build_renderer(output_mode, &app);
    let outcome = app
        .run_service
        .execute(app_command, renderer.as_mut(), &mut prompt)
        .await
        .map_err(|error| (4, error.to_string()))?;
    match outcome {
        AppCommandOutcome::ControlCompleted => Ok(()),
        AppCommandOutcome::Turn(summary) if expects_turn => {
            if let Some(exit) = terminal_run_exit(summary.status(), summary.interruption_cause()) {
                return Err(exit);
            }
            Ok(())
        }
        AppCommandOutcome::Turn(_) => Err((
            4,
            "a control command unexpectedly returned an admitted turn".to_string(),
        )),
    }
}

fn terminal_run_exit(
    status: SessionStatus,
    interruption_cause: Option<TurnInterruptionCause>,
) -> Option<(u8, String)> {
    match status {
        SessionStatus::Completed => None,
        SessionStatus::Cancelled => Some(cancelled_run_exit(interruption_cause)),
        SessionStatus::Failed => Some((4, "run failed".to_string())),
        SessionStatus::Idle | SessionStatus::Running => Some((
            4,
            format!("run returned non-terminal status {}", status.key()),
        )),
    }
}

fn cancelled_run_exit(cause: Option<TurnInterruptionCause>) -> (u8, String) {
    let message = match cause {
        Some(TurnInterruptionCause::UserStop) => "run cancelled by user",
        Some(TurnInterruptionCause::ApprovalAborted) => "run aborted at the permission request",
        Some(TurnInterruptionCause::TreeStopped) => "run stopped with its agent tree",
        Some(TurnInterruptionCause::AgentInterrupted) => "agent run interrupted",
        None => "run interrupted",
    };
    (130, message.to_string())
}

fn install_cli_interrupt_handler(command: &AppCommand, run_service: Arc<moyai::app::RunService>) {
    let AppCommand::Run(request) = command else {
        return;
    };
    let run_control = request.run_control.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            match run_service.request_root_execution_stop(&run_control).await {
                Ok(moyai::app::RootExecutionStopRequestOutcome::Accepted) => {
                    eprintln!("interrupt requested; cancelling active run...");
                }
                Ok(moyai::app::RootExecutionStopRequestOutcome::AlreadyPending) => {
                    eprintln!("interrupt already requested; waiting for the active run...");
                }
                Ok(moyai::app::RootExecutionStopRequestOutcome::Rejected) => {
                    eprintln!("interrupt arrived after the active run was already settled");
                }
                Ok(moyai::app::RootExecutionStopRequestOutcome::TargetChanged) => {
                    eprintln!(
                        "interrupt target changed before cancellation; replacement left running"
                    );
                }
                Err(error) => eprintln!("failed to apply interrupt: {error}"),
            }
        }
    });
}

fn hydrate_run_prompt(command: CliCommand) -> Result<CliCommand, String> {
    match command {
        CliCommand::Run(mut args) => {
            let stdin_text = read_stdin_if_piped()?;
            let prompt = match (args.prompt.take(), stdin_text) {
                (Some(existing), Some(stdin)) if !stdin.trim().is_empty() => {
                    Some(format!("{existing}\n{stdin}"))
                }
                (Some(existing), _) => Some(existing),
                (None, Some(stdin)) if !stdin.trim().is_empty() => Some(stdin),
                (None, _) => None,
            };
            if prompt
                .as_ref()
                .map(|value| value.trim().is_empty())
                .unwrap_or(true)
                && !args.review_uncommitted
                && args.review_branch.is_none()
                && args.session_id.is_none()
                && !args.continue_last
            {
                return Err("prompt is required unless resuming a session".to_string());
            }
            args.prompt = prompt;
            Ok(CliCommand::Run(args))
        }
        other => Ok(other),
    }
}

fn read_stdin_if_piped() -> Result<Option<String>, String> {
    if io::stdin().is_terminal() {
        return Ok(None);
    }
    let mut buffer = String::new();
    io::stdin()
        .read_to_string(&mut buffer)
        .map_err(|error| error.to_string())?;
    Ok(Some(buffer))
}

fn to_app_command(
    command: &CliCommand,
    app: &moyai::app::App,
    expected_active_turn: ActiveTurnExpectation,
) -> Result<AppCommand, String> {
    Ok(match command {
        CliCommand::Run(args) => AppCommand::Run(RunRequest {
            prompt: args.prompt.clone().unwrap_or_default(),
            session_id: app.resolved_run_session_id().or(args.session_id),
            continue_last: args.continue_last && app.resolved_run_session_id().is_none(),
            title: args.title.clone(),
            cwd: app.workspace.cwd.clone(),
            config: RunConfigInput::Layered {
                model: args.model_override.clone().unwrap_or_default(),
                base_url: String::new(),
                config_override: args.provider_connection_override.config_patch(),
            },
            output_mode: args.output_mode,
            show_reasoning_summary: args.show_reasoning_summary,
            prompt_dispatch: None,
            editor_context: Some(EditorContext {
                active_file: args.active_file.clone(),
                visible_files: args.visible_files.clone(),
                open_tabs: args.open_tabs.clone(),
                shell_family: app.config.shell.family.unwrap_or(if cfg!(windows) {
                    ShellFamily::PowerShell
                } else {
                    ShellFamily::Bash
                }),
                current_time_ms: SystemClock::now_ms(),
            }),
            review_request: if args.review_uncommitted {
                Some(ReviewRequest::Uncommitted)
            } else {
                args.review_branch
                    .as_ref()
                    .map(|base_ref| ReviewRequest::Branch {
                        base_ref: base_ref.clone(),
                    })
            },
            image_paths: args.image_paths.clone(),
            run_control: moyai::runtime::RunControl::new(),
            session_access_mode_adoption: None,
            agent_confirmation: None,
            agent_context: None,
            admission_kind: moyai::app::RunAdmissionKind::NewUserRun,
            expected_active_turn,
        }),
        CliCommand::SessionList(args) => AppCommand::SessionList(SessionListRequest {
            project_id: app.workspace.project_id,
            limit: args.limit,
        }),
        CliCommand::SessionLoaded(args) => AppCommand::SessionLoaded(SessionLoadedRequest {
            project_id: app.workspace.project_id,
            limit: args.limit,
            include_archived: args.include_archived,
        }),
        CliCommand::SessionSearch(args) => AppCommand::SessionSearch(SessionSearchRequest {
            project_id: app.workspace.project_id,
            query: args.query.clone(),
            limit: args.limit,
            include_archived: args.include_archived,
        }),
        CliCommand::SessionArchive(args) => AppCommand::SessionArchive(SessionArchiveRequest {
            session_id: args.session_id,
            archived: args.archived,
        }),
        CliCommand::SessionSettings(args) => {
            AppCommand::SessionSettingsUpdate(SessionSettingsUpdateRequest {
                session_id: args.session_id,
                cwd: args.cwd.clone(),
                model: args.model.clone(),
                base_url: args.provider_connection_override.base_url.clone(),
                provider_connection: session_provider_connection_from_cli(
                    &args.provider_connection_override,
                ),
                access_mode: args.access_mode,
                reset_model_parameters: args.reset_model_parameters,
                temperature: None,
                top_p: None,
                top_k: None,
                max_output_tokens: None,
            })
        }
        CliCommand::SessionTitle(args) => {
            AppCommand::SessionTitleUpdate(SessionTitleUpdateRequest {
                session_id: args.session_id,
                title: args.title.clone(),
            })
        }
        CliCommand::SessionInterrupt(args) => {
            let ActiveTurnExpectation::Turn { turn_id, revision } = expected_active_turn else {
                return Err(format!(
                    "session {} has no captured running turn to interrupt",
                    args.session_id
                ));
            };
            AppCommand::SessionInterrupt(SessionInterruptRequest {
                session_id: args.session_id,
                expected_turn_id: turn_id,
                expected_admission_revision: revision,
            })
        }
        CliCommand::SessionGoalGet(args) => AppCommand::SessionGoalGet(SessionGoalGetRequest {
            session_id: args.session_id,
        }),
        CliCommand::SessionGoalSet(args) => AppCommand::SessionGoalSet(SessionGoalSetRequest {
            session_id: args.session_id,
            expected_active_turn,
            objective: args.objective.clone(),
            status: args.status,
            token_budget: args.token_budget,
        }),
        CliCommand::SessionGoalClear(args) => {
            AppCommand::SessionGoalClear(SessionGoalClearRequest {
                session_id: args.session_id,
                expected_active_turn,
            })
        }
        CliCommand::SessionShow(args) => AppCommand::SessionShow(SessionShowRequest {
            session_id: args.session_id,
        }),
        CliCommand::SessionHistory(args) => AppCommand::SessionHistory(SessionHistoryRequest {
            session_id: args.session_id,
            offset: args.offset,
            limit: args.limit,
        }),
        CliCommand::SessionRead(args) => AppCommand::SessionRead(SessionReadRequest {
            session_id: args.session_id,
            history_offset: args.history_offset,
            history_limit: args.history_limit,
            turn_offset: args.turn_offset,
            turn_limit: args.turn_limit,
        }),
        CliCommand::SessionRejoin(args) => AppCommand::SessionRejoin(SessionRejoinRequest {
            session_id: args.session_id,
            history_offset: args.history_offset,
            history_limit: args.history_limit,
            turn_offset: args.turn_offset,
            turn_limit: args.turn_limit,
        }),
        CliCommand::SessionRollback(args) => AppCommand::SessionRollback(SessionRollbackRequest {
            session_id: args.session_id,
            num_turns: args.num_turns,
            history_offset: args.history_offset,
            history_limit: args.history_limit,
            turn_offset: args.turn_offset,
            turn_limit: args.turn_limit,
        }),
        CliCommand::SessionFork(args) => AppCommand::SessionFork(SessionForkRequest {
            source_session_id: args.source_session_id,
            title: args.title.clone(),
            history_offset: args.history_offset,
            history_limit: args.history_limit,
            turn_offset: args.turn_offset,
            turn_limit: args.turn_limit,
        }),
        CliCommand::SessionTurns(args) => AppCommand::SessionTurns(SessionTurnsRequest {
            session_id: args.session_id,
            offset: args.offset,
            limit: args.limit,
        }),
        CliCommand::SessionEvents(args) => AppCommand::SessionEvents(SessionEventsRequest {
            session_id: args.session_id,
            offset: args.offset,
            limit: args.limit,
        }),
        CliCommand::SessionSteer(args) => AppCommand::SessionSteer(SessionSteerRequest {
            session_id: args.session_id,
            prompt: args.prompt.clone(),
            cwd: args
                .directory
                .clone()
                .unwrap_or_else(|| app.workspace.cwd.clone()),
            image_paths: args.image_paths.clone(),
            client_user_message_id: None,
            expected_active_turn,
        }),
        CliCommand::ReplayRun(_)
        | CliCommand::ReplayReport(_)
        | CliCommand::ModelAvailability(_)
        | CliCommand::SchemaExport(_)
        | CliCommand::ContractSnapshot(_) => {
            unreachable!("harness command is handled before renderer dispatch")
        }
        CliCommand::Tui(_) | CliCommand::Desktop(_) => {
            unreachable!("interactive command is handled before renderer dispatch")
        }
    })
}

fn session_provider_connection_from_cli(
    provider: &ProviderConnectionOverrideArgs,
) -> Option<SessionProviderConnection> {
    provider
        .provider_profile
        .map(|profile| SessionProviderConnection {
            profile,
            api_key_env: provider.api_key_env.clone(),
            extra_headers: std::collections::BTreeMap::new(),
        })
}

fn command_output_mode(command: &CliCommand) -> OutputMode {
    match command {
        CliCommand::Run(args) => args.output_mode,
        CliCommand::SessionArchive(args) => args.output_mode,
        CliCommand::SessionList(args) => args.output_mode,
        CliCommand::SessionLoaded(args) => args.output_mode,
        CliCommand::SessionSearch(args) => args.output_mode,
        CliCommand::SessionSettings(args) => args.output_mode,
        CliCommand::SessionTitle(args) => args.output_mode,
        CliCommand::SessionInterrupt(args) => args.output_mode,
        CliCommand::SessionGoalGet(args) => args.output_mode,
        CliCommand::SessionGoalSet(args) => args.output_mode,
        CliCommand::SessionGoalClear(args) => args.output_mode,
        CliCommand::SessionShow(args) => args.output_mode,
        CliCommand::SessionHistory(args) => args.output_mode,
        CliCommand::SessionRead(args) => args.output_mode,
        CliCommand::SessionRejoin(args) => args.output_mode,
        CliCommand::SessionRollback(args) => args.output_mode,
        CliCommand::SessionFork(args) => args.output_mode,
        CliCommand::SessionTurns(args) => args.output_mode,
        CliCommand::SessionEvents(args) => args.output_mode,
        CliCommand::SessionSteer(args) => args.output_mode,
        CliCommand::ReplayRun(_)
        | CliCommand::ReplayReport(_)
        | CliCommand::ModelAvailability(_)
        | CliCommand::SchemaExport(_)
        | CliCommand::ContractSnapshot(_) => OutputMode::Json,
        CliCommand::Tui(_) | CliCommand::Desktop(_) => OutputMode::Human,
    }
}

fn build_renderer(mode: OutputMode, app: &moyai::app::App) -> Box<dyn EventRenderer> {
    match mode {
        OutputMode::Human => Box::new(HumanRenderer::with_file_change_roots(
            &app.workspace.root,
            app.workspace.authority_root(),
        )),
        OutputMode::Json => Box::new(JsonRenderer::new()),
    }
}

async fn run_model_availability_command(args: ModelAvailabilityArgs) -> Result<(), (u8, String)> {
    let start_dir = match args.directory.as_ref() {
        Some(directory) => directory.clone(),
        None => current_utf8_dir().map_err(|error| (3, error))?,
    };
    let config_args = RunArgs {
        prompt: None,
        session_id: None,
        continue_last: false,
        title: None,
        directory: args.directory.clone(),
        model_override: args.model_override.clone(),
        provider_connection_override: args.provider_connection_override.clone(),
        output_mode: OutputMode::Json,
        show_reasoning_summary: false,
        review_uncommitted: false,
        review_branch: None,
        active_file: None,
        open_tabs: Vec::new(),
        visible_files: Vec::new(),
        image_paths: Vec::new(),
    };
    let mut config = ConfigLoader::load(&start_dir, Some(&config_args))
        .map_err(|error| (3, error.to_string()))?;
    if args.openai_compatible_only {
        let mut legacy_override = args.provider_connection_override.clone();
        legacy_override.provider_profile = Some(ProviderProfile::from_legacy_modes(
            ProviderMetadataMode::OpenAiCompatibleOnly,
            config.model.provider_profile.api_mode(),
        ));
        config = moyai::config::merge::apply_patch(
            config,
            legacy_override
                .config_patch()
                .expect("the legacy compatibility flag always supplies a provider profile"),
        );
    }
    let report =
        moyai::llm::check_model_availability(&config, None, None, args.require_vision).await;
    let encoded = serde_json::to_string_pretty(&report).map_err(|error| (4, error.to_string()))?;
    if let Some(output) = args.output.as_ref() {
        write_cli_artifact_atomic(output, &encoded).map_err(|error| (4, error))?;
    }
    println!("{encoded}");
    if !matches!(report.status, moyai::llm::ModelAvailabilityStatus::Pass) {
        return Err((4, "model availability gate did not pass".to_string()));
    }
    Ok(())
}

fn run_harness_command(command: &CliCommand) -> Result<bool, String> {
    match command {
        CliCommand::SchemaExport(args) => {
            moyai::harness::schema::write_schema_files(&args.output)
                .map_err(|error| error.to_string())?;
            println!(
                "{}",
                serde_json::json!({
                    "status": "completed",
                    "kind": "schema_exported",
                    "output": args.output
                })
            );
            Ok(true)
        }
        CliCommand::ReplayRun(args) => {
            let mode = args.mode.parse::<ReplayMode>()?;
            let input = moyai::harness::ReplayRunInput {
                schema_version: "replay.run_input.v1".to_string(),
                run_id: None,
                mode,
                scenario_id: args.scenario_id.clone(),
                artifact_root: args.artifact_root.clone(),
                event_log: args.event_log.clone(),
                artifact_manifest: args.artifact_manifest.clone(),
                contract_registry: args.contract_registry.clone(),
                profile: ReplayProfile::default(),
            };
            let execution = moyai::harness::ReplayService::replay_with_evidence(input)
                .map_err(|error| error.to_string())?;
            persist_replay_execution(
                &execution,
                &args.artifact_root,
                &args.mode,
                args.data_dir.as_ref(),
            )?;
            moyai::harness::replay::write_report(&execution.report, &args.output)
                .map_err(|error| error.to_string())?;
            println!(
                "{}",
                serde_json::to_string(&execution.report).map_err(|error| error.to_string())?
            );
            if matches!(
                execution.report.status,
                moyai::harness::ReplayStatus::Fail | moyai::harness::ReplayStatus::Blocked
            ) {
                return Err(format!("replay did not pass: {}", execution.report.summary));
            }
            Ok(true)
        }
        CliCommand::ReplayReport(args) => {
            let store = open_harness_store(args.data_dir.as_ref())?;
            let run_id = args
                .run_id
                .parse::<HarnessRunId>()
                .map_err(|error| format!("invalid run id `{}`: {error}", args.run_id))?;
            let report = store
                .harness_replay_report_store()
                .get_report(run_id)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("replay report not found for run id `{}`", args.run_id))?;
            println!(
                "{}",
                serde_json::to_string(&report).map_err(|error| error.to_string())?
            );
            Ok(true)
        }
        CliCommand::ContractSnapshot(args) => {
            let source_path = args.source.clone();
            let (content_sha256, _) = hash_file(&source_path).map_err(|error| error.to_string())?;
            let record = ContractRecord {
                id: ContractId::new(format!("scenario.{}", args.scenario_id)),
                kind: ContractKind::Scenario,
                version: "manual".to_string(),
                source_path,
                content_sha256,
                schema_ref: None,
                model_visible_summary: Some(format!(
                    "Scenario contract snapshot for {}",
                    args.scenario_id
                )),
            };
            let encoded =
                serde_json::to_string_pretty(&vec![record]).map_err(|error| error.to_string())?;
            write_cli_artifact_atomic(&args.output, &encoded)?;
            println!(
                "{}",
                serde_json::json!({
                    "status": "completed",
                    "kind": "contract_snapshot_written",
                    "output": args.output
                })
            );
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn open_harness_store(data_dir: Option<&Utf8PathBuf>) -> Result<SqliteStore, String> {
    let paths = match data_dir {
        Some(data_dir) => StoragePaths {
            data_dir: data_dir.clone(),
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
        },
        None => StoragePaths::discover().map_err(|error| error.to_string())?,
    };
    let store = SqliteStore::open(&paths).map_err(|error| error.to_string())?;
    store.migrate().map_err(|error| error.to_string())?;
    Ok(store)
}

fn persist_replay_execution(
    execution: &ReplayExecution,
    artifact_root: &Utf8PathBuf,
    mode: &str,
    data_dir: Option<&Utf8PathBuf>,
) -> Result<(), String> {
    let store = open_harness_store(data_dir)?;
    let now = SystemClock::now_ms();
    let run = HarnessRunRecord {
        id: execution.report.run_id,
        session_id: None,
        protocol_turn_id: None,
        canonical_terminal_runtime_event_id: None,
        workspace_root: current_utf8_dir()?,
        artifact_root: artifact_root.clone(),
        mode: mode.to_string(),
        started_at_ms: now,
        completed_at_ms: Some(now),
        status: harness_run_status(execution.report.status),
    };
    store
        .harness_run_store()
        .upsert_run(&run)
        .map_err(|error| error.to_string())?;
    let event_store = store.harness_event_store();
    for event in &execution.events {
        event_store
            .append_event(event)
            .map_err(|error| error.to_string())?;
    }
    let artifact_store = store.harness_artifact_store();
    for artifact in &execution.artifacts {
        artifact_store
            .insert_artifact(artifact)
            .map_err(|error| error.to_string())?;
    }
    let contract_store = store.harness_contract_store();
    for contract in &execution.contracts {
        contract_store
            .upsert_contract(execution.report.run_id, contract)
            .map_err(|error| error.to_string())?;
    }
    let gate_store = store.harness_gate_result_store();
    for result in &execution.report.gate_results {
        gate_store
            .insert_gate_result(execution.report.run_id, result)
            .map_err(|error| error.to_string())?;
    }
    store
        .harness_replay_report_store()
        .save_report(&execution.report)
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn harness_run_status(status: ReplayStatus) -> HarnessRunStatus {
    match status {
        ReplayStatus::Pass => HarnessRunStatus::Pass,
        ReplayStatus::Fail => HarnessRunStatus::Fail,
        ReplayStatus::Blocked => HarnessRunStatus::Blocked,
    }
}

fn current_utf8_dir() -> Result<Utf8PathBuf, String> {
    Utf8PathBuf::from_path_buf(std::env::current_dir().map_err(|error| error.to_string())?)
        .map_err(|_| "current directory is not valid UTF-8".to_string())
}

fn write_cli_artifact_atomic(path: &Utf8PathBuf, text: &str) -> Result<(), String> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_str().is_empty() => parent.to_path_buf(),
        _ => current_utf8_dir()?,
    };
    std::fs::create_dir_all(parent.as_std_path()).map_err(|error| error.to_string())?;
    let mut temp =
        NamedTempFile::new_in(parent.as_std_path()).map_err(|error| error.to_string())?;
    temp.write_all(text.as_bytes())
        .map_err(|error| error.to_string())?;
    temp.as_file_mut()
        .sync_all()
        .map_err(|error| error.to_string())?;
    temp.persist(path.as_std_path())
        .map(|_| ())
        .map_err(|error| error.error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_cli_connection_becomes_one_durable_snapshot() {
        let provider = ProviderConnectionOverrideArgs {
            base_url: Some("https://provider.example/v1".to_string()),
            provider_profile: Some(ProviderProfile::OpenAiCompatible),
            api_key_env: Some("PROVIDER_KEY".to_string()),
        };

        let snapshot = session_provider_connection_from_cli(&provider)
            .expect("complete CLI connection has a durable snapshot");

        assert_eq!(snapshot.profile, ProviderProfile::OpenAiCompatible);
        assert_eq!(snapshot.api_key_env.as_deref(), Some("PROVIDER_KEY"));
        assert!(snapshot.extra_headers.is_empty());
        assert!(
            session_provider_connection_from_cli(&ProviderConnectionOverrideArgs {
                base_url: Some("https://provider.example/v1".to_string()),
                ..Default::default()
            })
            .is_none()
        );
    }

    #[test]
    fn cancelled_cli_exit_uses_only_the_typed_interruption_cause() {
        for (cause, expected) in [
            (
                Some(TurnInterruptionCause::UserStop),
                "run cancelled by user",
            ),
            (
                Some(TurnInterruptionCause::ApprovalAborted),
                "run aborted at the permission request",
            ),
            (
                Some(TurnInterruptionCause::TreeStopped),
                "run stopped with its agent tree",
            ),
            (
                Some(TurnInterruptionCause::AgentInterrupted),
                "agent run interrupted",
            ),
            (None, "run interrupted"),
        ] {
            assert_eq!(cancelled_run_exit(cause), (130, expected.to_string()));
        }
    }

    #[test]
    fn terminal_cli_exit_never_reports_failed_or_non_terminal_runs_as_success() {
        assert_eq!(terminal_run_exit(SessionStatus::Completed, None), None);
        assert_eq!(
            terminal_run_exit(SessionStatus::Failed, None),
            Some((4, "run failed".to_string()))
        );
        assert_eq!(
            terminal_run_exit(SessionStatus::Idle, None),
            Some((4, "run returned non-terminal status idle".to_string()))
        );
        assert_eq!(
            terminal_run_exit(SessionStatus::Running, None),
            Some((4, "run returned non-terminal status running".to_string()))
        );
        assert_eq!(
            terminal_run_exit(
                SessionStatus::Cancelled,
                Some(TurnInterruptionCause::UserStop)
            ),
            Some((130, "run cancelled by user".to_string()))
        );
    }
}
