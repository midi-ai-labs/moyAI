use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io::Read;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Weak};
use std::time::Duration;

use base64::Engine as _;
use camino::{Utf8Path, Utf8PathBuf};
use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;

use crate::agent::context_manager::ContextManager;
use crate::agent::mode::CollaborationMode;
use crate::agent::shared::{AgentRunOutcome, SharedRunContext, SharedRunOutcome, SharedYield};
use crate::agent::turn_context::TurnContext as RuntimeTurnContext;
use crate::agent::{AgentLoop, AgentRunRequest};
use crate::app::agent_runtime::{AgentRuntimeContinuationOutcome, AgentRuntimeExecution};
use crate::app::session_title::{derive_session_title, is_placeholder_session_title};
use crate::app::{
    AppCommand, ReviewRequest, RunAdmissionKind, RunConfigInput, RunRequest, SessionArchiveRequest,
    SessionEventsRequest, SessionForkRequest, SessionGoalClearRequest, SessionGoalGetRequest,
    SessionGoalSetRequest, SessionHistoryRequest, SessionIdleAdmissionRequest,
    SessionInterruptRequest, SessionListRequest, SessionLoadedRequest, SessionReadRequest,
    SessionRejoinRequest, SessionRollbackRequest, SessionSearchRequest,
    SessionSettingsUpdateRequest, SessionShowRequest, SessionSteerRequest,
    SessionTitleUpdateRequest, SessionTurnsRequest,
};
use crate::cli::{ConfirmationPrompt, EventRenderer};
use crate::config::model::PartialResolvedConfig;
use crate::config::{
    ModelConfig, ProviderEndpoint, ResolvedConfig, ResolvedTurnConfig,
    merge::apply_patch as apply_config_patch,
};
use crate::error::{AgentError, AppRunError, RuntimeError};
use crate::harness::{HarnessRecordingSink, NativeHarnessRecorder};
use crate::llm::model_policy::{ModelPolicy, ProviderCapabilities, ResolvedTurnPolicy};
use crate::llm::validate_image_bytes;
use crate::protocol::{
    AdditionalContextEntry, AdditionalContextKind, CanonicalRuntimeEventProjector,
    ProtocolEventStore, ProtocolRecordingSink, SteerTurn, UserInputItem, UserTurn,
};
use crate::runtime::{
    ActiveRunInterruptOutcome, GRACEFUL_TASK_ABORT_TIMEOUT, LocalTaskExecutor, OwnedTaskHandle,
    RootAdmissionReceipt, RootAdmissionSettlement, RootAdmissionStopPlan,
    RootAdmissionStopSealOutcome, RootExecutionLocalStop, RootExecutionStopDisposition,
    RunCancelOutcome, RunCancellationCause, RunControl, RunEventSink, SessionRuntimeEventHub,
};
use crate::session::{
    ActiveTurnExpectation, AdmissionId, DispatchTransformKind,
    ExactExecutionInterruptRequestOutcome, ExactRootExecutionValidation, ImagePart,
    PromptDispatchPart, RunSummary, SessionProviderConnection, SessionRecord, SessionRepository,
    SessionSelector, SessionSettingsPatch, SessionStartRequest, SessionStatus,
    ThreadGoalClearResult, ThreadGoalGetResult, ThreadGoalSetResult, ThreadGoalStatus,
    validate_thread_goal_objective,
};
use crate::storage::{
    StoreBundle,
    session_repo::{
        ActiveGoalTurnAdmission, RUN_ADMISSION_HEARTBEAT_INTERVAL_MS,
        RunAdmissionLeaseRenewalOutcome,
    },
};
use crate::workspace::{PathGuard, branch_review_scope, uncommitted_review_scope};

const DEFAULT_SESSION_SHOW_LIMIT: usize = 100;
const MAX_WORKFLOW_COMMAND_BYTES: usize = 16 * 1024;
const MAX_EXPANDED_WORKFLOW_BYTES: usize = 64 * 1024;
const WORKFLOW_ARGUMENT_PLACEHOLDER: &str = "{{args}}";

enum SingleRunOutcome {
    Turn(RunSummary),
    Yielded(SharedYield),
    ControlCompleted,
    IdleGoalInactive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RootExecutionStopPlan {
    admission: RootAdmissionStopPlan,
}

impl RootExecutionStopPlan {
    pub(crate) fn session_id_hint(self) -> Option<crate::session::SessionId> {
        self.admission
            .pending
            .map(|pending| pending.session_id)
            .or_else(|| {
                self.admission
                    .last_admitted
                    .map(|receipt| receipt.session_id)
            })
    }

    pub(crate) fn has_durable_owner(self) -> bool {
        self.admission.pending.is_some() || self.admission.last_admitted.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootExecutionStopSealOutcome {
    Acquired(RootExecutionStopPlan),
    AlreadySealed,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootExecutionStopRequestOutcome {
    Accepted,
    AlreadyPending,
    Rejected,
    TargetChanged,
}

/// Application-level settlement for dispatching an ordinary exact-root Stop request.
///
/// `Applied` means the durable request or an exact already-settled local root was accepted; the
/// worker remains the sole terminal owner while commit reservations drain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExactRootExecutionStopOutcome {
    Applied { cancelled: bool },
    TargetChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RootExecutionStopClaim {
    pub(crate) session_id: Option<crate::session::SessionId>,
    pub(crate) expected_active_turn: Option<ActiveTurnExpectation>,
    pub(crate) durable_outcome: Option<ExactRootExecutionStopOutcome>,
    pub(crate) local_stop: Option<RootExecutionLocalStop>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalRootExecutionStopOutcome {
    Applied,
    Rejected,
    TargetChanged,
    NotOwned,
}

struct RootExecutionStopLeaseGuard<'a> {
    control: &'a RunControl,
    plan: RootExecutionStopPlan,
    committed: bool,
}

impl RootExecutionStopLeaseGuard<'_> {
    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for RootExecutionStopLeaseGuard<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        self.control
            .release_root_admission_stop_seal(self.plan.admission.seal_id);
    }
}

#[derive(Debug, Clone)]
pub enum AppCommandOutcome {
    Turn(RunSummary),
    ControlCompleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetainedSessionAccess {
    RootVisibleRead,
    AgentOwnerRequired(&'static str),
}

fn external_session_command_access(
    command: &AppCommand,
) -> Option<(crate::session::SessionId, RetainedSessionAccess)> {
    let access = match command {
        AppCommand::Run(_)
        | AppCommand::SessionList(_)
        | AppCommand::SessionLoaded(_)
        | AppCommand::SessionSearch(_) => return None,
        AppCommand::SessionShow(request) => {
            (request.session_id, RetainedSessionAccess::RootVisibleRead)
        }
        AppCommand::SessionGoalGet(request) => {
            (request.session_id, RetainedSessionAccess::RootVisibleRead)
        }
        AppCommand::SessionIdleAdmission(request) => {
            (request.session_id, RetainedSessionAccess::RootVisibleRead)
        }
        AppCommand::SessionHistory(request) => {
            (request.session_id, RetainedSessionAccess::RootVisibleRead)
        }
        AppCommand::SessionRead(request) => {
            (request.session_id, RetainedSessionAccess::RootVisibleRead)
        }
        AppCommand::SessionRejoin(request) => {
            (request.session_id, RetainedSessionAccess::RootVisibleRead)
        }
        AppCommand::SessionTurns(request) => {
            (request.session_id, RetainedSessionAccess::RootVisibleRead)
        }
        AppCommand::SessionEvents(request) => {
            (request.session_id, RetainedSessionAccess::RootVisibleRead)
        }
        AppCommand::SessionArchive(request) => (
            request.session_id,
            RetainedSessionAccess::AgentOwnerRequired("archived"),
        ),
        AppCommand::SessionSettingsUpdate(request) => (
            request.session_id,
            RetainedSessionAccess::AgentOwnerRequired("have its settings changed"),
        ),
        AppCommand::SessionTitleUpdate(request) => (
            request.session_id,
            RetainedSessionAccess::AgentOwnerRequired("have its title changed"),
        ),
        AppCommand::SessionInterrupt(request) => (
            request.session_id,
            RetainedSessionAccess::AgentOwnerRequired("be interrupted directly"),
        ),
        AppCommand::SessionGoalSet(request) => (
            request.session_id,
            RetainedSessionAccess::AgentOwnerRequired("have its goal changed"),
        ),
        AppCommand::SessionGoalClear(request) => (
            request.session_id,
            RetainedSessionAccess::AgentOwnerRequired("have its goal cleared"),
        ),
        AppCommand::SessionRollback(request) => (
            request.session_id,
            RetainedSessionAccess::AgentOwnerRequired("be rolled back"),
        ),
        AppCommand::SessionFork(request) => (
            request.source_session_id,
            RetainedSessionAccess::AgentOwnerRequired("be used as a fork source"),
        ),
        AppCommand::SessionSteer(request) => (
            request.session_id,
            RetainedSessionAccess::AgentOwnerRequired("be steered directly"),
        ),
    };
    Some(access)
}

#[derive(Clone)]
pub struct RunService {
    store: StoreBundle,
    config: crate::config::ResolvedConfig,
    workspace: crate::workspace::Workspace,
    session_service: crate::session::SessionService,
    agent_loop: AgentLoop,
    session_event_hub: SessionRuntimeEventHub,
    agent_runtime: Weak<crate::app::AgentRuntime>,
    hub_route: Option<crate::hub::HubTurnRoute>,
    shared_run: Option<SharedRunContext>,
    retained_edit_images: Option<(crate::session::SessionId, Vec<ImagePart>)>,
    verify_new_conversation: bool,
}

impl RunService {
    pub fn new(
        store: StoreBundle,
        config: crate::config::ResolvedConfig,
        workspace: crate::workspace::Workspace,
        session_service: crate::session::SessionService,
        agent_loop: AgentLoop,
        session_event_hub: SessionRuntimeEventHub,
        agent_runtime: Arc<crate::app::AgentRuntime>,
    ) -> Self {
        Self {
            store,
            config,
            workspace,
            session_service,
            agent_loop,
            session_event_hub,
            agent_runtime: Arc::downgrade(&agent_runtime),
            hub_route: None,
            shared_run: None,
            retained_edit_images: None,
            verify_new_conversation: false,
        }
    }

    #[cfg(feature = "tauri-desktop")]
    pub(crate) async fn resume_project_memory(&self) {
        self.agent_loop.resume_memory(&self.config).await;
    }

    fn agent_runtime(&self) -> Result<Arc<crate::app::AgentRuntime>, AppRunError> {
        self.agent_runtime.upgrade().ok_or_else(|| {
            AppRunError::Message(
                "process runtime was shut down while this run service was still in use".to_string(),
            )
        })
    }

    pub(crate) fn with_hub_turn(&self, route: crate::hub::HubTurnRoute) -> Self {
        let mut service = self.clone();
        service.agent_loop = service.agent_loop.with_hub_turn(route.clone());
        service.hub_route = Some(route);
        service
    }

    pub(crate) fn with_new_conversation_verification(&self) -> Self {
        let mut service = self.clone();
        service.verify_new_conversation = true;
        service
    }

    /// The text-edit command supplies canonical snapshots for this exact draft session.
    /// Continuation turns reuse canonical history and must not append these images again.
    pub(crate) fn with_retained_edit_images(
        &self,
        session_id: crate::session::SessionId,
        images: Vec<ImagePart>,
    ) -> Self {
        let mut service = self.clone();
        service.retained_edit_images = Some((session_id, images));
        service
    }

    fn run_image_attachments(&self, request: &RunRequest) -> Result<Vec<ImagePart>, AppRunError> {
        let mut images = load_image_attachments(&request.cwd, &request.image_paths)?;
        if matches!(request.admission_kind, RunAdmissionKind::NewUserRun)
            && let Some((session_id, retained)) = &self.retained_edit_images
        {
            if request.session_id != Some(*session_id) || self.shared_run.is_some() {
                return Err(AppRunError::Message(
                    "編集する会話が変わりました。元の発言から編集を開き直してください。".into(),
                ));
            }
            images.extend(retained.iter().cloned());
            crate::llm::image_validation::validate_retained_images(&images)
                .map_err(AppRunError::Message)?;
        }
        Ok(images)
    }

    pub(crate) fn with_delegated_hub_execution(
        &self,
        cancel: CancellationToken,
    ) -> Result<(Self, Option<crate::hub::HubExecutionGuard>), crate::hub::HubError> {
        match &self.hub_route {
            Some(factory) => {
                let route = factory.fork_delegated(cancel)?;
                let guard = route.execution_guard();
                Ok((self.with_hub_turn(route), Some(guard)))
            }
            None => Ok((self.clone(), None)),
        }
    }

    /// Preserve the receiver's cancellation authority for commands that can outlive a turn.
    pub(crate) fn with_managed_shell_lifetime(
        &self,
        lifetime: CancellationToken,
        scope_id: ulid::Ulid,
    ) -> Self {
        let mut service = self.clone();
        service.agent_loop = service
            .agent_loop
            .with_managed_shell_lifetime(lifetime, scope_id);
        service
    }

    /// A received immutable input copy belongs only to this run. Its owner keeps
    /// the directory alive until execution settles; it grants no write authority.
    pub(crate) fn with_remote_input_root(&self, root: &camino::Utf8Path) -> Self {
        let mut service = self.clone();
        service
            .workspace
            .path_policy
            .additional_read_roots
            .push(root.to_owned());
        service
            .config
            .permissions
            .additional_read_roots
            .push(root.to_owned());
        service
    }

    pub fn agent_activity_records(
        &self,
        root_session_id: crate::session::SessionId,
    ) -> Vec<crate::app::AgentActivityRecord> {
        self.agent_runtime
            .upgrade()
            .map(|runtime| runtime.activity_records(root_session_id))
            .unwrap_or_default()
    }

    pub async fn durable_agent_activity_records(
        &self,
        root_session_id: crate::session::SessionId,
    ) -> Result<Vec<crate::app::AgentActivityRecord>, AppRunError> {
        self.agent_runtime()?
            .durable_activity_records(root_session_id)
            .await
            .map_err(AppRunError::Message)
    }

    /// Acquires the canonical admission seal for one exact logical root execution.
    ///
    /// The returned plan is the only Stop candidate authority. Read-only projections may decide
    /// which UI action to route here, but they are never reused as the durable cancellation plan.
    pub(crate) fn seal_root_execution_for_stop(
        &self,
        expected_root_scope_control: &RunControl,
    ) -> Result<RootExecutionStopSealOutcome, AppRunError> {
        let admission = match expected_root_scope_control.seal_root_admission_for_stop() {
            RootAdmissionStopSealOutcome::Acquired(plan) => plan,
            RootAdmissionStopSealOutcome::AlreadySealed => {
                return Ok(RootExecutionStopSealOutcome::AlreadySealed);
            }
            RootAdmissionStopSealOutcome::RejectedClosed
            | RootAdmissionStopSealOutcome::SequenceExhausted => {
                return Ok(RootExecutionStopSealOutcome::Rejected);
            }
        };
        Ok(RootExecutionStopSealOutcome::Acquired(
            RootExecutionStopPlan { admission },
        ))
    }

    /// Resolves one sealed root task through pending admission settlement, durable exact CAS, and
    /// only then process-local cancellation. No scheduler retry or target re-sampling is used.
    pub(crate) async fn claim_root_execution_stop(
        &self,
        expected_root_scope_control: &RunControl,
        plan: RootExecutionStopPlan,
    ) -> Result<RootExecutionStopClaim, AppRunError> {
        let mut lease = RootExecutionStopLeaseGuard {
            control: expected_root_scope_control,
            plan,
            committed: false,
        };
        let selected_receipt = match plan.admission.pending {
            Some(_) => match expected_root_scope_control
                .wait_root_admission_settlement(plan.admission)
                .await
                .map_err(|error| {
                    AppRunError::Message(format!(
                        "the exact root admission Stop plan became stale: {error:?}"
                    ))
                })? {
                RootAdmissionSettlement::Admitted(receipt) => Some(receipt),
                RootAdmissionSettlement::Aborted => plan.admission.last_admitted,
            },
            None => plan.admission.last_admitted,
        };
        let session_id = selected_receipt
            .map(|receipt| receipt.session_id)
            .or_else(|| plan.admission.pending.map(|pending| pending.session_id));
        if plan
            .admission
            .pending
            .is_some_and(|pending| Some(pending.session_id) != session_id)
            || plan
                .admission
                .last_admitted
                .is_some_and(|receipt| Some(receipt.session_id) != session_id)
        {
            return Err(AppRunError::Message(
                "one root Stop plan contained admissions from different sessions".to_string(),
            ));
        }

        let Some(receipt) = selected_receipt else {
            let local_stop =
                self.commit_local_root_execution_stop(expected_root_scope_control, false)?;
            if !local_stop.stop_accepted()
                || !expected_root_scope_control
                    .commit_root_admission_stop_seal(plan.admission.seal_id)
            {
                return Ok(RootExecutionStopClaim {
                    session_id,
                    expected_active_turn: None,
                    durable_outcome: None,
                    local_stop: None,
                });
            }
            lease.commit();
            return Ok(RootExecutionStopClaim {
                session_id,
                expected_active_turn: None,
                durable_outcome: None,
                local_stop: Some(local_stop),
            });
        };

        let session_id = session_id.expect("a durable root Stop candidate owns a session");
        let expected = ActiveTurnExpectation::Turn {
            turn_id: receipt.turn_id,
            revision: receipt.revision,
        };
        let validation = self
            .session_service
            .validate_root_execution_at_expectation(session_id, receipt.turn_id, receipt.revision)
            .await?;
        if matches!(validation, ExactRootExecutionValidation::TargetChanged) {
            return Ok(RootExecutionStopClaim {
                session_id: Some(session_id),
                expected_active_turn: Some(expected),
                durable_outcome: Some(ExactRootExecutionStopOutcome::TargetChanged),
                local_stop: None,
            });
        }
        let terminal_already_settled = matches!(validation, ExactRootExecutionValidation::Terminal);
        let remote_stop_prepared = if terminal_already_settled {
            false
        } else {
            self.prepare_origin_turn_stop(receipt)?
        };
        if !terminal_already_settled {
            let interrupt = self
                .session_service
                .request_exact_execution_interrupt(
                    session_id,
                    receipt.turn_id,
                    receipt.revision,
                    crate::protocol::TurnInterruptionCause::UserStop,
                )
                .await?;
            if matches!(
                interrupt,
                ExactExecutionInterruptRequestOutcome::TargetChanged
            ) {
                return Ok(RootExecutionStopClaim {
                    session_id: Some(session_id),
                    expected_active_turn: Some(expected),
                    durable_outcome: Some(ExactRootExecutionStopOutcome::TargetChanged),
                    local_stop: None,
                });
            }
        }
        let local_stop = self.commit_local_root_execution_stop(
            expected_root_scope_control,
            terminal_already_settled,
        )?;
        if !expected_root_scope_control.commit_root_admission_stop_seal(plan.admission.seal_id) {
            return Err(AppRunError::Message(
                "the exact root admission Stop lease was lost before local commit".to_string(),
            ));
        }
        let outcome = ExactRootExecutionStopOutcome::Applied {
            cancelled: !terminal_already_settled,
        };
        lease.commit();
        if remote_stop_prepared {
            self.dispatch_prepared_origin_turn_stop().await?;
        }
        Ok(RootExecutionStopClaim {
            session_id: Some(session_id),
            expected_active_turn: Some(expected),
            durable_outcome: Some(outcome),
            local_stop: Some(local_stop),
        })
    }

    /// Reserve the remote Stop before changing the local exact turn. A prepared
    /// receipt cannot be sent by a reconnecting worker until the local UserStop
    /// CAS is visible in durable storage.
    fn prepare_origin_turn_stop(&self, receipt: RootAdmissionReceipt) -> Result<bool, AppRunError> {
        if self
            .store
            .session_repo()
            .has_received_execution_owner(receipt.session_id)?
        {
            return Ok(false);
        }
        let attempted = self
            .store
            .session_repo()
            .turn_attempted_team_delegation(receipt.session_id, receipt.turn_id)?;
        let network = self.store.device_network();
        if !attempted {
            let Some(ref network) = network else {
                return Ok(false);
            };
            if !network
                .origin_turn_has_pending_submission(
                    &receipt.session_id.to_string(),
                    &receipt.turn_id.to_string(),
                )
                .map_err(AppRunError::Message)?
            {
                return Ok(false);
            }
        }
        let network = network.ok_or_else(|| {
            AppRunError::Message(
                "This turn used another PC; restore its Hub connection before stopping it".into(),
            )
        })?;
        if !network
            .prepare_origin_turn_stop(
                &receipt.session_id.to_string(),
                &receipt.turn_id.to_string(),
                receipt.revision,
            )
            .map_err(AppRunError::Message)?
        {
            return Err(AppRunError::Message(
                "This turn used another PC; restore its Hub connection before stopping it".into(),
            ));
        }
        Ok(true)
    }

    async fn dispatch_prepared_origin_turn_stop(&self) -> Result<(), AppRunError> {
        let network = self.store.device_network().ok_or_else(|| {
            AppRunError::Message("Hub Stop was saved but the connection is unavailable".into())
        })?;
        network
            .agent_retry_origin_turn_stops()
            .await
            .map_err(|error| {
                AppRunError::Message(format!(
                    "This PC stopped the turn; Hub Stop is saved and will retry: {error}"
                ))
            })?;
        Ok(())
    }

    /// Commits an exact root Stop that won before this task published any durable admission.
    ///
    /// The acquired admission seal remains installed and the stable outer control is cancelled,
    /// so a later `begin_root_admission` cannot cross this pre-admission Stop.
    pub(crate) fn claim_unadmitted_root_execution_stop(
        &self,
        expected_root_scope_control: &RunControl,
        plan: RootExecutionStopPlan,
    ) -> Result<RootExecutionStopClaim, AppRunError> {
        if plan.has_durable_owner() {
            return Err(AppRunError::Message(
                "a durable root admission must be settled by the async Stop coordinator"
                    .to_string(),
            ));
        }
        let mut lease = RootExecutionStopLeaseGuard {
            control: expected_root_scope_control,
            plan,
            committed: false,
        };
        let local_stop =
            self.commit_local_root_execution_stop(expected_root_scope_control, false)?;
        if !local_stop.stop_accepted()
            || !expected_root_scope_control.commit_root_admission_stop_seal(plan.admission.seal_id)
        {
            return Ok(RootExecutionStopClaim {
                session_id: None,
                expected_active_turn: None,
                durable_outcome: None,
                local_stop: None,
            });
        }
        lease.commit();
        Ok(RootExecutionStopClaim {
            session_id: None,
            expected_active_turn: None,
            durable_outcome: None,
            local_stop: Some(local_stop),
        })
    }

    fn commit_local_root_execution_stop(
        &self,
        expected_root_scope_control: &RunControl,
        terminal_already_settled: bool,
    ) -> Result<RootExecutionLocalStop, AppRunError> {
        let cause =
            RunCancellationCause::Interruption(crate::protocol::TurnInterruptionCause::UserStop);
        if let Some(runtime) = self.agent_runtime.upgrade()
            && let Some(accepted) = runtime
                .cancel_root_execution_at_scope_control(
                    expected_root_scope_control,
                    crate::protocol::TurnInterruptionCause::UserStop,
                    terminal_already_settled,
                )
                .map_err(AppRunError::Message)?
        {
            return Ok(accepted);
        }
        let disposition = if terminal_already_settled {
            RootExecutionStopDisposition::TerminalAlreadySettled
        } else {
            match expected_root_scope_control.request_cancel_local(cause.clone()) {
                RunCancelOutcome::Applied => RootExecutionStopDisposition::Applied,
                RunCancelOutcome::Deferred(_) => RootExecutionStopDisposition::Deferred,
                RunCancelOutcome::Rejected
                    if expected_root_scope_control.cause().as_ref() == Some(&cause) =>
                {
                    RootExecutionStopDisposition::AlreadyUserStopped
                }
                RunCancelOutcome::Rejected => RootExecutionStopDisposition::AlreadyClassified,
            }
        };
        Ok(RootExecutionLocalStop { disposition })
    }

    /// Applies ordinary User Stop to one stable logical root task on every interactive surface.
    ///
    /// The admission seal prevents a retained continuation from crossing the request. Only the
    /// exact current root execution is classified; descendants retain their independent controls.
    pub async fn request_root_execution_stop(
        &self,
        root_scope_control: &RunControl,
    ) -> Result<RootExecutionStopRequestOutcome, AppRunError> {
        let plan = match self.seal_root_execution_for_stop(root_scope_control)? {
            RootExecutionStopSealOutcome::Acquired(plan) => plan,
            RootExecutionStopSealOutcome::AlreadySealed => {
                return Ok(RootExecutionStopRequestOutcome::AlreadyPending);
            }
            RootExecutionStopSealOutcome::Rejected => {
                return Ok(RootExecutionStopRequestOutcome::Rejected);
            }
        };
        let claim = if plan.has_durable_owner() {
            self.claim_root_execution_stop(root_scope_control, plan)
                .await?
        } else {
            self.claim_unadmitted_root_execution_stop(root_scope_control, plan)?
        };
        if matches!(
            claim.durable_outcome,
            Some(ExactRootExecutionStopOutcome::Applied { .. })
        ) || claim
            .local_stop
            .is_some_and(RootExecutionLocalStop::stop_accepted)
        {
            Ok(RootExecutionStopRequestOutcome::Accepted)
        } else if matches!(
            claim.durable_outcome,
            Some(ExactRootExecutionStopOutcome::TargetChanged)
        ) {
            Ok(RootExecutionStopRequestOutcome::TargetChanged)
        } else {
            Ok(RootExecutionStopRequestOutcome::Rejected)
        }
    }

    /// The resource lease retains this root's lifetime until its monitor has acknowledged stop.
    /// Terminal turns may still own processes after ordinary turn cancellation is sealed.
    pub(crate) fn stop_local_resource_processes(&self, control: &RunControl) {
        if let Some(receipt) = control.root_admission_snapshot().last_admitted {
            self.agent_loop
                .managed_shells()
                .cancel_local(receipt.session_id);
        }
    }

    /// Wakes one exact process-local root turn after its durable UserStop CAS applied.
    ///
    /// This is used by non-current session rows and CLI-style exact-turn commands that do not
    /// own a stable retained root-scope capability. It never classifies descendants.
    pub(crate) fn cancel_local_root_execution_at_turn(
        &self,
        session_id: crate::session::SessionId,
        expected_turn_id: crate::protocol::TurnId,
        expected_revision: u64,
        cause: crate::protocol::TurnInterruptionCause,
    ) -> LocalRootExecutionStopOutcome {
        let expected_cause = RunCancellationCause::Interruption(cause);
        let control = self.store.active_runs().run_control(session_id);
        match self.store.active_runs().cancel_turn_at_target(
            session_id,
            crate::runtime::ActiveRunTurnTarget {
                turn_id: expected_turn_id,
                admission_revision: expected_revision,
            },
            cause,
        ) {
            ActiveRunInterruptOutcome::Applied | ActiveRunInterruptOutcome::Deferred => {
                LocalRootExecutionStopOutcome::Applied
            }
            ActiveRunInterruptOutcome::AlreadyClassified => {
                if control.is_some_and(|control| control.cause().as_ref() == Some(&expected_cause))
                {
                    LocalRootExecutionStopOutcome::Applied
                } else {
                    LocalRootExecutionStopOutcome::Rejected
                }
            }
            ActiveRunInterruptOutcome::TargetChanged => {
                LocalRootExecutionStopOutcome::TargetChanged
            }
            ActiveRunInterruptOutcome::NotActive => LocalRootExecutionStopOutcome::NotOwned,
        }
    }

    /// Stops one exact captured root execution without granting same-scope continuation
    /// promotion. This is the shared boundary for background rows and CLI session interrupt.
    pub(crate) async fn cancel_exact_root_execution(
        &self,
        session_id: crate::session::SessionId,
        expected_turn_id: crate::protocol::TurnId,
        expected_revision: u64,
    ) -> Result<ExactRootExecutionStopOutcome, AppRunError> {
        let expected_receipt = RootAdmissionReceipt {
            session_id,
            turn_id: expected_turn_id,
            revision: expected_revision,
        };
        let remote_stop_prepared = self.prepare_origin_turn_stop(expected_receipt)?;
        match self
            .session_service
            .request_exact_execution_interrupt(
                session_id,
                expected_turn_id,
                expected_revision,
                crate::protocol::TurnInterruptionCause::UserStop,
            )
            .await?
        {
            ExactExecutionInterruptRequestOutcome::Recorded
            | ExactExecutionInterruptRequestOutcome::AlreadyRequested => {}
            ExactExecutionInterruptRequestOutcome::TargetChanged => {
                return Ok(ExactRootExecutionStopOutcome::TargetChanged);
            }
        }
        let local_scope = self
            .agent_runtime
            .upgrade()
            .map(|runtime| runtime.root_scope_control_for_session(session_id))
            .transpose()
            .map_err(AppRunError::Message)?
            .flatten();
        if let Some(root_scope_control) = local_scope {
            let plan = match self.seal_root_execution_for_stop(&root_scope_control)? {
                RootExecutionStopSealOutcome::Acquired(plan) => plan,
                RootExecutionStopSealOutcome::AlreadySealed
                | RootExecutionStopSealOutcome::Rejected => {
                    if remote_stop_prepared {
                        self.dispatch_prepared_origin_turn_stop().await?;
                    }
                    return Ok(ExactRootExecutionStopOutcome::Applied { cancelled: true });
                }
            };
            let mut lease = RootExecutionStopLeaseGuard {
                control: &root_scope_control,
                plan,
                committed: false,
            };
            if plan.admission.pending.is_some()
                || plan.admission.last_admitted != Some(expected_receipt)
            {
                if remote_stop_prepared {
                    self.dispatch_prepared_origin_turn_stop().await?;
                }
                return Ok(ExactRootExecutionStopOutcome::Applied { cancelled: true });
            }
            let _ = self.commit_local_root_execution_stop(&root_scope_control, false)?;
            if !root_scope_control.commit_root_admission_stop_seal(plan.admission.seal_id) {
                return Err(AppRunError::Message(
                    "the exact root admission Stop lease was lost before local commit".to_string(),
                ));
            }
            lease.commit();
            if remote_stop_prepared {
                self.dispatch_prepared_origin_turn_stop().await?;
            }
            return Ok(ExactRootExecutionStopOutcome::Applied { cancelled: true });
        }
        let _ = self.cancel_local_root_execution_at_turn(
            session_id,
            expected_turn_id,
            expected_revision,
            crate::protocol::TurnInterruptionCause::UserStop,
        );
        if remote_stop_prepared {
            self.dispatch_prepared_origin_turn_stop().await?;
        }
        Ok(ExactRootExecutionStopOutcome::Applied { cancelled: true })
    }

    /// Interrupts one exact retained child turn, mirroring Codex's `(thread_id, turn_id)`
    /// boundary while retaining moyAI's durable lineage identity.
    pub async fn interrupt_agent_turn_exact(
        &self,
        root_session_id: crate::session::SessionId,
        agent_path: &str,
        child_session_id: crate::session::SessionId,
        expected_turn_id: crate::protocol::TurnId,
        expected_admission_revision: u64,
    ) -> Result<bool, AppRunError> {
        let path = crate::runtime::AgentPath::try_from(agent_path)
            .map_err(|error| AppRunError::Message(format!("invalid Sub Agent path: {error}")))?;
        if path.is_root() {
            return Err(AppRunError::Message(
                "the root task cannot be interrupted through the Sub Agent surface".to_string(),
            ));
        }
        let edge = self
            .store
            .session_repo()
            .session_spawn_edge_for_child(child_session_id)
            .await?
            .ok_or_else(|| {
                AppRunError::Message(format!(
                    "session {child_session_id} is not a retained Sub Agent"
                ))
            })?;
        if edge.root_session_id != root_session_id
            || edge.child_session_id != child_session_id
            || edge.agent_path != path.as_str()
        {
            return Err(AppRunError::Message(
                "the exact Sub Agent lineage changed before interrupt was applied".to_string(),
            ));
        }
        let request_outcome = self
            .session_service
            .request_exact_execution_interrupt(
                child_session_id,
                expected_turn_id,
                expected_admission_revision,
                crate::protocol::TurnInterruptionCause::AgentInterrupted,
            )
            .await?;
        if request_outcome == ExactExecutionInterruptRequestOutcome::TargetChanged {
            return Ok(false);
        }
        let local_outcome = self.store.active_runs().cancel_turn_at_target(
            child_session_id,
            crate::runtime::ActiveRunTurnTarget {
                turn_id: expected_turn_id,
                admission_revision: expected_admission_revision,
            },
            crate::protocol::TurnInterruptionCause::AgentInterrupted,
        );
        if matches!(
            local_outcome,
            ActiveRunInterruptOutcome::Applied | ActiveRunInterruptOutcome::Deferred
        ) && let Ok(runtime) = self.agent_runtime()
        {
            runtime.schedule_cancelled_agent_worker_abort(
                root_session_id,
                path.as_str(),
                child_session_id,
                expected_turn_id,
            );
        }
        Ok(true)
    }

    pub async fn wait_for_agent_tree_quiescence(
        &self,
        root_session_id: crate::session::SessionId,
    ) -> Result<(), AppRunError> {
        self.agent_runtime()?
            .wait_for_tree_quiescence(root_session_id)
            .await
            .map_err(AppRunError::Message)
    }

    pub async fn execute(
        self: &Arc<Self>,
        command: AppCommand,
        renderer: &mut dyn EventRenderer,
        prompt: &mut dyn ConfirmationPrompt,
    ) -> Result<AppCommandOutcome, AppRunError> {
        if let Some((session_id, access)) = external_session_command_access(&command) {
            if access != RetainedSessionAccess::RootVisibleRead
                && self
                    .store
                    .remote_job_store()
                    .job_id_for_session(session_id)?
                    .is_some()
            {
                return Err(AppRunError::Message(
                    "received jobs must be controlled through their remote job owner".into(),
                ));
            }
            self.ensure_retained_session_access(session_id, access, None)
                .await?;
        }
        match command {
            AppCommand::Run(request) => self.execute_run(request, renderer, prompt).await,
            AppCommand::SessionArchive(request) => self
                .execute_session_archive(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionList(request) => self
                .execute_session_list(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionLoaded(request) => self
                .execute_session_loaded(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionSearch(request) => self
                .execute_session_search(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionSettingsUpdate(request) => self
                .execute_session_settings_update(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionTitleUpdate(request) => self
                .execute_session_title_update(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionInterrupt(request) => self
                .execute_session_interrupt(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionGoalGet(request) => self
                .execute_session_goal_get(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionGoalSet(request) => self
                .execute_session_goal_set(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionGoalClear(request) => self
                .execute_session_goal_clear(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionIdleAdmission(request) => self
                .execute_session_idle_admission(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionShow(request) => self
                .execute_session_show(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionHistory(request) => self
                .execute_session_history(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionRead(request) => self
                .execute_session_read(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionRejoin(request) => self
                .execute_session_rejoin(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionRollback(request) => self
                .execute_session_rollback(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionFork(request) => self
                .execute_session_fork(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionTurns(request) => self
                .execute_session_turns(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionEvents(request) => self
                .execute_session_events(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
            AppCommand::SessionSteer(request) => self
                .execute_session_steer(request, renderer)
                .await
                .map(|()| AppCommandOutcome::ControlCompleted),
        }
    }

    async fn ensure_retained_session_access(
        &self,
        session_id: crate::session::SessionId,
        access: RetainedSessionAccess,
        agent_context: Option<&crate::app::AgentRunContext>,
    ) -> Result<(), AppRunError> {
        if access == RetainedSessionAccess::RootVisibleRead && agent_context.is_none() {
            return Ok(());
        }
        if let Some(context) = agent_context
            && context.session_id() != session_id
        {
            return Err(AppRunError::Message(format!(
                "agent context session {} does not match requested session {}",
                context.session_id(),
                session_id
            )));
        }
        let retained_agent_edge = self
            .store
            .session_repo()
            .session_spawn_edge_for_child(session_id)
            .await?;
        match (retained_agent_edge.as_ref(), agent_context) {
            (Some(edge), Some(context))
                if context.root_session_id() == edge.root_session_id
                    && context.path().as_str() == edge.agent_path =>
            {
                Ok(())
            }
            (Some(edge), Some(context)) => Err(AppRunError::Message(format!(
                "agent context {} in root tree {} does not own retained session {} at {}",
                context.path(),
                context.root_session_id(),
                edge.child_session_id,
                edge.agent_path
            ))),
            (Some(_), None) if access == RetainedSessionAccess::RootVisibleRead => Ok(()),
            (Some(_), None) => {
                let RetainedSessionAccess::AgentOwnerRequired(operation) = access else {
                    unreachable!("root-visible reads were handled above");
                };
                Err(AppRunError::Message(format!(
                    "session {session_id} is a retained sub-agent and cannot {operation} through a root-visible command; resume its root task or use the owning agent's collaboration tools"
                )))
            }
            (None, Some(context)) if context.is_sub_agent() => Err(AppRunError::Message(format!(
                "agent context {} has no durable spawn edge for session {}",
                context.path(),
                context.session_id()
            ))),
            (None, _) => Ok(()),
        }
    }

    async fn context_manager(
        &self,
        session_id: crate::session::SessionId,
        allow_empty_agent_mailbox_context: bool,
    ) -> Result<ContextManager, AppRunError> {
        let mut context_builder = ContextManager::active_history_builder();
        let snapshot = self
            .store
            .protocol_event_store()
            .visit_active_history_pages_for_session(
                session_id,
                crate::protocol::MAX_PROTOCOL_PAGE_LIMIT,
                &mut |page| {
                    context_builder.ingest_page(page.items);
                    Ok(())
                },
            )?;
        let context = context_builder.finish(snapshot.append_fence, snapshot.canonical_count);
        if !allow_empty_agent_mailbox_context && !context.has_model_context() {
            return Err(AppRunError::Message(
                "cannot build runtime input without active canonical model context".to_string(),
            ));
        }
        Ok(context)
    }

    /// Execute one Hub-issued attempt. Checkpoints resume only their exact local canonical turn.
    /// The caller owns Hub admission and waits for real process drain before reporting a yield.
    pub async fn execute_shared(
        self: &Arc<Self>,
        mut request: RunRequest,
        shared: SharedRunContext,
        renderer: &mut dyn EventRenderer,
        prompt: &mut dyn ConfirmationPrompt,
    ) -> Result<SharedRunOutcome, AppRunError> {
        shared.validate().map_err(AppRunError::Message)?;
        if request.session_id.is_some()
            || request.continue_last
            || !matches!(&request.config, RunConfigInput::Resolved(_))
            || request.agent_context.is_some()
            || request.prompt_dispatch.is_some()
            || request.editor_context.is_some()
            || request.review_request.is_some()
            || !request.image_paths.is_empty()
            || !matches!(request.admission_kind, RunAdmissionKind::NewUserRun)
        {
            return Err(AppRunError::Message(
                "shared execution requires resolved Runner configuration and cannot borrow a private session or local input context".into(),
            ));
        }
        if shared.resume.is_some() {
            if let Some(archive) = shared
                .resume
                .as_ref()
                .and_then(|resume| resume.archive.as_ref())
            {
                self.store.session_repo().restore_shared_archive(
                    &shared,
                    archive,
                    &self.workspace,
                    &self.config,
                    self.store.paths(),
                )?;
            }
            let checkpoint = self.store.session_repo().validate_shared_resume(&shared)?;
            request.session_id = Some(checkpoint.session_id);
            request.prompt.clear();
            request.title = None;
        } else if request.prompt.trim().is_empty() {
            return Err(AppRunError::Message(
                "new shared execution requires a prompt".into(),
            ));
        }
        let mut service = (**self).clone();
        service.agent_loop = service.agent_loop.with_shared_run(shared.clone());
        service.shared_run = Some(shared);
        match Arc::new(service)
            .execute_single_run(request, renderer, prompt, None)
            .await?
        {
            SingleRunOutcome::Turn(summary) => Ok(SharedRunOutcome::Completed(summary)),
            SingleRunOutcome::Yielded(yielded) => Ok(SharedRunOutcome::Yielded(yielded)),
            _ => Err(AppRunError::Message(
                "shared execution did not produce a run outcome".into(),
            )),
        }
    }

    async fn execute_run(
        self: &Arc<Self>,
        request: RunRequest,
        renderer: &mut dyn EventRenderer,
        prompt: &mut dyn ConfirmationPrompt,
    ) -> Result<AppCommandOutcome, AppRunError> {
        let _foreground = crate::agent::memory::foreground();
        if request.agent_context.is_some() {
            return self.execute_run_inner(request, renderer, prompt).await;
        }
        // An earlier connection reset may have retired the identity while an
        // older build left its machine registration behind. Reconcile it before
        // taking the shared execution lease; current publications stay in force.
        tokio::task::spawn_blocking(|| {
            crate::runner::operations::retire_reset_resources().map(drop)
        })
        .await
        .map_err(|_| AppRunError::Message("共有実行登録の終了状態を確認できません。".into()))?
        .map_err(|error| AppRunError::Message(error.message))?;
        let publication = crate::runtime::resource_admission::PublicationGuard::acquire()
            .map_err(|e| AppRunError::Message(e.to_string()))?;
        let resource = crate::runner::shared::external::LocalResourceLease::acquire(
            &self.workspace.root,
            &self.store,
            &request.run_control,
            request.title.as_deref().unwrap_or(&request.prompt),
            if matches!(request.admission_kind, RunAdmissionKind::RemoteTask { .. }) {
                crate::runner::shared::external::ResourceCaller::LegacyRemote
            } else {
                crate::runner::shared::external::ResourceCaller::Local
            },
            request.session_id,
        )
        .await
        .map_err(|e| AppRunError::Message(e.to_string()))?;
        let control = request.run_control.clone();
        if let Some(resource) = &resource {
            let watch = resource.watch(self.clone(), control.clone());
            self.agent_runtime()?
                .retain_resource_drain(move || watch)
                .map_err(AppRunError::Message)?;
        }
        let result = self.execute_run_inner(request, renderer, prompt).await;
        let session = match &result {
            Ok(AppCommandOutcome::Turn(summary)) => Some(summary.session_id()),
            _ => control
                .root_admission_snapshot()
                .last_admitted
                .map(|receipt| receipt.session_id),
        };
        let success = matches!(&result,Ok(AppCommandOutcome::Turn(summary)) if summary.status()==SessionStatus::Completed);
        if let (Some(resource), Some(session)) = (&resource, session) {
            if let Err(error) = resource.bind_session(session) {
                eprintln!("Local resource session could not retain its exact owner: {error}");
            }
        }
        let service = self.clone();
        self.agent_runtime()?.retain_resource_drain(move || async move {
            let _publication=publication;
            if let Some(session)=session {
                let tree=service.wait_for_agent_tree_quiescence(session).await;
                let shells=service.agent_loop.managed_shells();
                while shells.has_local_work(session) {tokio::time::sleep(std::time::Duration::from_millis(100)).await;}
                if let Err(error)=tree {eprintln!("Resource drain could not prove agent-tree completion: {error}");return;}
            }
            if let Some(resource)=resource {
                if let Err(error)=resource.finish(success,serde_json::json!({"version":1,"session_id":session,"source":"local","success":success})).await {eprintln!("Resource completion requires reconciliation: {error}");}
            }
        }).map_err(AppRunError::Message)?;
        result
    }

    async fn execute_run_inner(
        self: &Arc<Self>,
        request: RunRequest,
        renderer: &mut dyn EventRenderer,
        prompt: &mut dyn ConfirmationPrompt,
    ) -> Result<AppCommandOutcome, AppRunError> {
        ensure_run_admission_contract(&request, None)?;
        let allow_idle_goal_continuation =
            !matches!(request.admission_kind, RunAdmissionKind::RemoteTask { .. })
                && request.agent_context.is_none()
                && allows_goal_idle_continuation_after_run(&request.prompt)?;
        let mut summary = match self
            .execute_single_run(request.clone(), renderer, prompt, None)
            .await?
        {
            SingleRunOutcome::Turn(summary) => summary,
            SingleRunOutcome::Yielded(_) => {
                unreachable!("ordinary execution cannot yield shared work")
            }
            SingleRunOutcome::ControlCompleted => {
                return Ok(AppCommandOutcome::ControlCompleted);
            }
            SingleRunOutcome::IdleGoalInactive => {
                unreachable!("an explicit run does not require an active goal")
            }
        };
        if !allow_idle_goal_continuation || summary.status() != SessionStatus::Completed {
            return Ok(AppCommandOutcome::Turn(summary));
        }

        'continuations: loop {
            if summary.waits_for_user() {
                break;
            }
            let preclaimed_root_execution = match self
                .agent_runtime()?
                .begin_root_continuation_with_run_service(
                    summary.session_id(),
                    request.run_control.clone(),
                    request.agent_confirmation.clone(),
                    Arc::clone(self),
                )
                .map_err(AppRunError::Message)?
            {
                AgentRuntimeContinuationOutcome::Admitted(execution) => Some(execution),
                AgentRuntimeContinuationOutcome::Blocked => break 'continuations,
                // A root turn owns continuation admission independently of descendants. If
                // another exact root owner won the race, do not spin or wait for the tree.
                AgentRuntimeContinuationOutcome::NotReady => break 'continuations,
                AgentRuntimeContinuationOutcome::Invalid => {
                    return Err(AppRunError::Message(format!(
                        "session {} could not admit an idle goal continuation from its retained root task scope",
                        summary.session_id()
                    )));
                }
            };
            let continuation_request = RunRequest {
                prompt: String::new(),
                session_id: Some(summary.session_id()),
                continue_last: false,
                title: None,
                cwd: request.cwd.clone(),
                config: request.config.clone(),
                output_mode: request.output_mode,
                show_reasoning_summary: request.show_reasoning_summary,
                prompt_dispatch: None,
                editor_context: None,
                review_request: None,
                image_paths: Vec::new(),
                run_control: request.run_control.clone(),
                session_access_mode_adoption: None,
                agent_confirmation: request.agent_confirmation.clone(),
                agent_context: request.agent_context.clone(),
                admission_kind: RunAdmissionKind::RootContinuation {
                    predecessor_turn_id: summary.turn_id(),
                    predecessor_revision: summary.admission_revision(),
                },
                expected_active_turn: ActiveTurnExpectation::Idle {
                    latest_turn_id: Some(summary.turn_id()),
                    revision: summary.admission_revision(),
                },
            };
            match self
                .execute_single_run(
                    continuation_request,
                    renderer,
                    prompt,
                    preclaimed_root_execution,
                )
                .await?
            {
                SingleRunOutcome::Turn(next_summary) => summary = next_summary,
                SingleRunOutcome::Yielded(_) => {
                    unreachable!("ordinary continuation cannot yield shared work")
                }
                SingleRunOutcome::ControlCompleted => break 'continuations,
                SingleRunOutcome::IdleGoalInactive => break 'continuations,
            }
        }

        Ok(AppCommandOutcome::Turn(summary))
    }

    async fn execute_single_run(
        self: &Arc<Self>,
        request: RunRequest,
        renderer: &mut dyn EventRenderer,
        prompt: &mut dyn ConfirmationPrompt,
        mut root_agent_execution: Option<AgentRuntimeExecution>,
    ) -> Result<SingleRunOutcome, AppRunError> {
        let root_scope_control = request.run_control.clone();
        let mut turn_run_control = root_agent_execution
            .as_ref()
            .map(AgentRuntimeExecution::run_control);
        let result = self
            .execute_single_run_inner(
                request,
                renderer,
                prompt,
                &root_scope_control,
                &mut root_agent_execution,
                &mut turn_run_control,
            )
            .await;
        let terminal_control = turn_run_control.as_ref().unwrap_or(&root_scope_control);
        match result {
            Ok(SingleRunOutcome::Yielded(yielded)) => {
                debug_assert!(root_agent_execution.is_none());
                Ok(SingleRunOutcome::Yielded(yielded))
            }
            Ok(SingleRunOutcome::IdleGoalInactive) => {
                let execution = root_agent_execution.take().ok_or_else(|| {
                    AppRunError::Message(
                        "inactive goal continuation did not retain its preclaimed root execution"
                            .to_string(),
                    )
                })?;
                self.agent_runtime()?
                    .release_unadmitted_root_continuation(execution)
                    .map_err(AppRunError::Message)?;
                Ok(SingleRunOutcome::IdleGoalInactive)
            }
            Ok(SingleRunOutcome::Turn(summary)) => {
                let completed = Ok(summary);
                if let Some(execution) = root_agent_execution.take() {
                    self.agent_runtime()?.complete_root(
                        execution,
                        &completed,
                        terminal_control.cause(),
                    );
                }
                Ok(SingleRunOutcome::Turn(
                    completed.expect("completed run result"),
                ))
            }
            Ok(SingleRunOutcome::ControlCompleted) => {
                if let Some(execution) = root_agent_execution.take() {
                    self.agent_runtime()?
                        .release_unadmitted_root_continuation(execution)
                        .map_err(AppRunError::Message)?;
                }
                Ok(SingleRunOutcome::ControlCompleted)
            }
            Err(error) => {
                classify_run_error(terminal_control, &error);
                let failed = Err(error);
                if let Some(execution) = root_agent_execution.take() {
                    self.agent_runtime()?.complete_root(
                        execution,
                        &failed,
                        terminal_control.cause(),
                    );
                }
                Err(failed.expect_err("failed run result"))
            }
        }
    }

    async fn execute_single_run_inner(
        self: &Arc<Self>,
        mut request: RunRequest,
        renderer: &mut dyn EventRenderer,
        prompt: &mut dyn ConfirmationPrompt,
        root_scope_control: &RunControl,
        root_agent_execution: &mut Option<AgentRuntimeExecution>,
        turn_run_control: &mut Option<RunControl>,
    ) -> Result<SingleRunOutcome, AppRunError> {
        ensure_run_admission_contract(&request, root_agent_execution.as_ref())?;
        let continuation_has_agent_updates = root_agent_execution
            .as_ref()
            .map(|execution| execution.context.has_pending_mailbox_input())
            .transpose()
            .map_err(AppRunError::Message)?
            .unwrap_or(false);
        let requires_active_goal =
            root_agent_execution.is_some() && !continuation_has_agent_updates;
        let slash_goal_command = if self.shared_run.is_some()
            || matches!(request.admission_kind, RunAdmissionKind::RemoteTask { .. })
        {
            None
        } else {
            parse_goal_slash_command(&request.prompt)?
        };
        let selector = match (request.session_id, request.continue_last) {
            (Some(id), false) => SessionSelector::ById(id),
            (None, true) => SessionSelector::Latest,
            (None, false) => SessionSelector::New,
            (Some(_), true) => {
                return Err(AppRunError::Message(
                    "`--session` and `--continue-last` cannot be combined".to_string(),
                ));
            }
        };
        let session_settings = self.session_settings_for_selector(&selector).await?;
        if let Some(session) = session_settings.as_ref() {
            let access = match slash_goal_command.as_ref() {
                Some(GoalSlashCommand::Get) => RetainedSessionAccess::RootVisibleRead,
                Some(
                    GoalSlashCommand::Clear
                    | GoalSlashCommand::SetStatus(_)
                    | GoalSlashCommand::SetObjective(_),
                ) => RetainedSessionAccess::AgentOwnerRequired("have its goal changed"),
                None => RetainedSessionAccess::AgentOwnerRequired("run as a root task"),
            };
            self.ensure_retained_session_access(session.id, access, request.agent_context.as_ref())
                .await?;
        } else if let Some(context) = request.agent_context.as_ref() {
            return Err(AppRunError::Message(format!(
                "agent context {} cannot start or select a different session from {}",
                context.path(),
                context.session_id()
            )));
        }
        if let Some(command) = slash_goal_command.clone() {
            match command {
                GoalSlashCommand::SetObjective(objective) => {
                    request.prompt = objective.clone();
                    request.prompt_dispatch = Some(PromptDispatchPart::raw(&objective));
                }
                GoalSlashCommand::Get
                | GoalSlashCommand::Clear
                | GoalSlashCommand::SetStatus(_) => {
                    let session_id = self
                        .session_id_for_goal_slash_control(&selector)
                        .await?
                        .ok_or_else(|| {
                            AppRunError::Message(
                                "Usage: /goal [<objective>|clear|pause|resume]. The session must start before you can view or change a goal."
                                    .to_string(),
                            )
                        })?;
                    return self
                        .execute_goal_slash_control(
                            session_id,
                            command,
                            request.expected_active_turn,
                            renderer,
                        )
                        .await
                        .map(|()| SingleRunOutcome::ControlCompleted);
                }
            }
        }
        let effective_config = materialize_run_config(
            self.config.clone(),
            session_settings.as_ref(),
            &request.config,
        );
        if self.shared_run.is_some()
            && session_settings.as_ref().is_some_and(|session| {
                session.access_mode != effective_config.permissions.access_mode
            })
        {
            return Err(AppRunError::Message(
                "shared checkpoint access mode differs from the current Runner environment".into(),
            ));
        }
        let should_generate_session_title = matches!(&selector, SessionSelector::New)
            && request
                .title
                .as_deref()
                .is_none_or(is_placeholder_session_title)
            && !request.prompt.trim().is_empty();
        let image_parts = self.run_image_attachments(&request)?;
        let prepared = if self.shared_run.is_some() {
            PreparedRunTurn {
                prompt: request.prompt.clone(),
                prompt_dispatch: Some(PromptDispatchPart::raw(&request.prompt)),
            }
        } else {
            prepare_run_turn(&self.workspace, &request)?
        };
        let mut runtime_config = self
            .hub_route
            .as_ref()
            .map_or(effective_config.clone(), |route| {
                route.runtime_config(&effective_config)
            });
        // Resolve against this turn's connection, after session and per-run overrides.
        if self.hub_route.is_none() && self.agent_loop.uses_direct_catalog() {
            let cancel = request.run_control.token();
            let windows = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                windows = crate::llm::model_probe::discover_context_windows(&runtime_config, false) => Some(windows),
            };
            if let Some(windows) = windows {
                windows.apply_main(&mut runtime_config);
            }
        }
        if !image_parts.is_empty() && !runtime_config.model.supports_images {
            return Err(AppRunError::Message(format!(
                "configured model `{}` does not advertise image support; choose a vision-capable model before sending images",
                runtime_config.model.model
            )));
        }

        let mut session_context = self
            .session_service
            .start_with_verification(
                SessionStartRequest {
                    selector,
                    title: request.title.clone(),
                    cwd: request.cwd.clone(),
                    model: effective_config.model.model.clone(),
                    base_url: effective_config.model.base_url.clone(),
                    access_mode: effective_config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &effective_config.model,
                    )),
                },
                self.workspace.clone(),
                self.verify_new_conversation
                    && self.shared_run.is_none()
                    && request.agent_context.is_none(),
            )
            .await?;
        let collaboration_mode = {
            if let Some(shared) = self.shared_run.as_ref() {
                if shared.continuation.is_some() {
                    self.store.session_repo().seed_shared_continuation(
                        shared,
                        session_context.session.id,
                        self.store.paths(),
                    )?;
                    // This newly created session now contains imported turn identities. Admit
                    // after that exact canonical state, rather than expecting an empty session.
                    request.expected_active_turn = self
                        .session_service
                        .active_turn_expectation_for_session(session_context.session.id)
                        .await?
                        .ok_or_else(|| {
                            AppRunError::Message("shared continuation session is missing".into())
                        })?;
                }
            }
            resolve_session_collaboration_mode(&self.session_service, session_context.session.id)
                .await?
        };
        if let Some(network) = self.store.device_network() {
            network
                .augment_runtime_config(&mut runtime_config, session_context.session.id)
                .await;
        }
        // Session defaults above retain Direct settings. This run's policy uses logical Hub
        // identities; the allocated gateway target exists only inside each ChatRequest.
        let effective_config = runtime_config;
        let mode = collaboration_mode;
        let turn_policy = Arc::new(ResolvedTurnPolicy::resolve(
            &mode,
            ModelPolicy::from_config(&effective_config),
            ProviderCapabilities::from_config(&effective_config),
            effective_config.model.reasoning_summary,
        )?);
        let turn_config = Arc::new(
            ResolvedTurnConfig::capture(effective_config.clone())
                .map_err(|error| AppRunError::Message(error.to_string()))?
                .with_model_override(&turn_policy.model.id)
                .map_err(|error| AppRunError::Message(error.to_string()))?,
        );
        let supplied_agent_context = request.agent_context.clone();
        let preclaimed_agent_context = root_agent_execution
            .as_ref()
            .map(|execution| execution.context.clone());
        if supplied_agent_context.is_some() && preclaimed_agent_context.is_some() {
            return Err(AppRunError::Message(
                "a run cannot combine a supplied agent context with a preclaimed root continuation"
                    .to_string(),
            ));
        }
        let provided_agent_context = supplied_agent_context.or(preclaimed_agent_context);
        if let Some(context) = provided_agent_context.as_ref() {
            if context.session_id() != session_context.session.id {
                return Err(AppRunError::Message(format!(
                    "agent context session {} does not match requested session {}",
                    context.session_id(),
                    session_context.session.id
                )));
            }
        }
        let root_confirmation = if provided_agent_context.is_none() {
            Some(request.agent_confirmation.clone().ok_or_else(|| {
                AppRunError::Message(
                    "root execution requires a shared permission confirmation channel".to_string(),
                )
            })?)
        } else {
            None
        };
        let shared_checkpoint = self
            .shared_run
            .as_ref()
            .map(|shared| shared.checkpoint())
            .transpose()
            .map_err(AppRunError::Message)?
            .flatten();
        let protocol_turn_id = shared_checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.turn_id)
            .unwrap_or_else(crate::protocol::TurnId::new);
        let resumed_turn_time = shared_checkpoint
            .as_ref()
            .map(|checkpoint| {
                self.store
                    .session_repo()
                    .shared_turn_start_time(checkpoint.session_id, checkpoint.turn_id)
            })
            .transpose()?
            .flatten();
        let initial_user_turn = build_initial_user_turn(
            protocol_turn_id,
            &prepared,
            &image_parts,
            request.editor_context.clone(),
        );
        let agent_trigger_history_item_id = match request.admission_kind {
            RunAdmissionKind::AgentTrigger { history_item_id } => Some(history_item_id),
            _ => None,
        };
        let agent_owner_resume_request_id = match request.admission_kind {
            RunAdmissionKind::OwnerResume { request_id } => Some(request_id),
            _ => None,
        };
        if (agent_trigger_history_item_id.is_some() || agent_owner_resume_request_id.is_some())
            && initial_user_turn.is_some()
        {
            return Err(AppRunError::Message(
                "an agent-triggered turn cannot also carry an initial user turn".to_string(),
            ));
        }
        let process_run_lease = self
            .store
            .try_acquire_run_process_lease(session_context.session.id)?;
        let mut root_admission_guard = match request.admission_kind {
            RunAdmissionKind::NewUserRun | RunAdmissionKind::RemoteTask { .. } | RunAdmissionKind::RootContinuation { .. } => Some(
                root_scope_control
                    .begin_root_admission(session_context.session.id, protocol_turn_id)
                    .map_err(|error| {
                        AppRunError::Message(format!(
                            "the exact root task could not publish its durable admission plan: {error:?}"
                        ))
                    })?,
            ),
            RunAdmissionKind::AgentTrigger { .. } | RunAdmissionKind::OwnerResume { .. } => None,
        };
        let admission = if let Some(shared) = self
            .shared_run
            .as_ref()
            .filter(|shared| shared.resume.is_some())
        {
            Some(self.store.session_repo().resume_shared_run(shared)?)
        } else {
            match request.admission_kind {
                RunAdmissionKind::RemoteTask { job_id } => {
                    self.store
                        .session_repo()
                        .admit_remote_task(
                            session_context.session.id,
                            protocol_turn_id,
                            job_id,
                            initial_user_turn.as_ref().ok_or_else(|| {
                                AppRunError::Message("remote task omitted its initial input".into())
                            })?,
                        )
                        .await?
                }
                RunAdmissionKind::AgentTrigger { history_item_id } => {
                    self.store
                        .session_repo()
                        .admit_agent_triggered_turn(
                            session_context.session.id,
                            protocol_turn_id,
                            history_item_id,
                        )
                        .await?
                }
                RunAdmissionKind::OwnerResume { request_id } => {
                    self.store
                        .session_repo()
                        .admit_owner_resume_turn(
                            session_context.session.id,
                            protocol_turn_id,
                            request_id,
                        )
                        .await?
                }
                RunAdmissionKind::RootContinuation {
                    predecessor_turn_id,
                    predecessor_revision,
                } => {
                    if slash_goal_command.is_some() {
                        return Err(AppRunError::Message(
                            "an automatic root continuation cannot execute a slash command"
                                .to_string(),
                        ));
                    }
                    match self
                        .store
                        .session_repo()
                        .admit_root_continuation_turn_with_initial_user_turn(
                            session_context.session.id,
                            protocol_turn_id,
                            initial_user_turn.as_ref(),
                            predecessor_turn_id,
                            predecessor_revision,
                            requires_active_goal,
                        )
                        .await?
                    {
                        ActiveGoalTurnAdmission::Admitted(snapshot) => Some(snapshot),
                        ActiveGoalTurnAdmission::GoalInactive => {
                            drop(root_admission_guard.take());
                            drop(process_run_lease);
                            return Ok(SingleRunOutcome::IdleGoalInactive);
                        }
                        ActiveGoalTurnAdmission::Unavailable => None,
                    }
                }
                RunAdmissionKind::NewUserRun => match slash_goal_command.as_ref() {
                    Some(GoalSlashCommand::SetObjective(objective)) => {
                        match request.expected_active_turn {
                        ActiveTurnExpectation::Idle {
                            latest_turn_id,
                            revision,
                        } => {
                            self.store
                                .session_repo()
                                .admit_session_turn_with_goal_objective_and_initial_user_turn_after_latest(
                                    session_context.session.id,
                                    protocol_turn_id,
                                    objective,
                                    initial_user_turn.as_ref(),
                                    latest_turn_id,
                                    revision,
                                )
                                .await?
                        }
                        ActiveTurnExpectation::Turn { .. } => unreachable!(
                            "active-turn Run requests are rejected before admission"
                        ),
                    }
                    }
                    _ => match request.expected_active_turn {
                        ActiveTurnExpectation::Idle {
                            latest_turn_id,
                            revision,
                        } => {
                            self.store
                                .session_repo()
                                .admit_session_turn_with_initial_user_turn_after_latest(
                                    session_context.session.id,
                                    protocol_turn_id,
                                    initial_user_turn.as_ref(),
                                    latest_turn_id,
                                    revision,
                                )
                                .await?
                        }
                        ActiveTurnExpectation::Turn { .. } => {
                            unreachable!("active-turn Run requests are rejected before admission")
                        }
                    },
                },
            }
        };
        let Some(admission) = admission else {
            if let Some(guard) = root_admission_guard.take() {
                guard.abort().map_err(|error| {
                    AppRunError::Message(format!(
                        "the rejected root admission could not settle its exact plan: {error:?}"
                    ))
                })?;
            }
            let current = self
                .store
                .session_repo()
                .get_session(session_context.session.id)
                .await?;
            return Err(AppRunError::Message(format!(
                "session {} could not start because its current status is {}; only one run may be admitted per session",
                current.id,
                current.status.key()
            )));
        };
        // Only the admission transaction decides which path this turn takes.
        session_context.session.formal_verification = admission.formal_verification;
        let admission_revision = admission.admission_revision;
        if let Some(guard) = root_admission_guard.take() {
            guard.commit(admission_revision).map_err(|error| {
                AppRunError::Message(format!(
                    "the admitted root turn could not publish its canonical receipt: {error:?}"
                ))
            })?;
        }
        let root_admission_owner = matches!(
            request.admission_kind,
            RunAdmissionKind::NewUserRun
                | RunAdmissionKind::RemoteTask { .. }
                | RunAdmissionKind::RootContinuation { .. }
        )
        .then(|| root_scope_control.clone());
        let post_admission_control = turn_run_control
            .as_ref()
            .unwrap_or(root_scope_control)
            .clone();
        renew_admitted_run_lease_with_terminal_cancel(
            self.store.session_repo(),
            session_context.session.id,
            admission.admission_id.clone(),
            protocol_turn_id,
            root_admission_owner.clone(),
            post_admission_control,
            provided_agent_context.clone(),
        )
        .await?;
        let root_admission_stop_cancelled = matches!(
            root_scope_control
                .wait_for_root_admission_stop_resolution()
                .await,
            crate::runtime::RootAdmissionStopResolution::Cancelled
        );
        let slash_goal_result =
            matches!(slash_goal_command, Some(GoalSlashCommand::SetObjective(_)))
                .then(|| {
                    admission
                        .goal
                        .as_ref()
                        .map(|goal| ThreadGoalSetResult {
                            goal: goal.goal.clone(),
                        })
                        .ok_or_else(|| {
                            AppRunError::Message(
                                "atomic goal admission did not return its captured goal"
                                    .to_string(),
                            )
                        })
                })
                .transpose();
        let admitted_goal = admission.goal.as_ref().map(|goal| {
            crate::agent::goal_steering::GoalSnapshot::capture(goal.goal_id.clone(), &goal.goal)
        });
        let initial_user_history_item_id = admission.initial_user_history_item_id;
        let admission_id = admission.admission_id;
        let session_id = session_context.session.id;
        let slash_goal_result = slash_goal_result.and_then(|result| {
            if let Some(result) = result.as_ref() {
                renderer.render_thread_goal_set(result)?;
            }
            Ok(result)
        });
        let mut renderer_sink = RendererSink {
            renderer,
            show_reasoning_summary: request.show_reasoning_summary,
        };
        let recorder = NativeHarnessRecorder::start_best_effort_for_turn(
            &self.store,
            Some(session_id),
            self.workspace.authority_root().to_path_buf(),
            protocol_turn_id,
        );
        let mut harness_sink = HarnessRecordingSink::new(recorder, &mut renderer_sink);
        let mut sink = ProtocolRecordingSink::new(
            self.store.protocol_event_store(),
            Some(session_id),
            protocol_turn_id,
            &mut harness_sink,
        )
        .with_admission_id(admission_id.clone())
        .with_runtime_event_publisher(self.session_event_hub.publisher())
        .with_canonical_runtime_projector(CanonicalRuntimeEventProjector::new(
            self.store.protocol_event_store(),
            self.store.harness_run_store(),
            self.session_event_hub.publisher(),
        ));
        if root_admission_stop_cancelled {
            let stop_terminal_control = turn_run_control.as_ref().unwrap_or(root_scope_control);
            let result = finish_admitted_run_with_terminal_fanout(
                &self.store,
                session_id,
                admission_id,
                protocol_turn_id,
                stop_terminal_control,
                Err(AppRunError::Message(
                    "root admission was stopped before post-admission execution began".to_string(),
                )),
                Ok(()),
                &mut sink,
            )
            .await;
            drop(sink);
            drop(harness_sink);
            drop(renderer_sink);
            drop(process_run_lease);
            return result.map(|summary| {
                SingleRunOutcome::Turn(summary.with_admission_revision(admission_revision))
            });
        }
        if let Err(error) = slash_goal_result {
            let result = finish_admitted_run_with_terminal_fanout(
                &self.store,
                session_id,
                admission_id,
                protocol_turn_id,
                &request.run_control,
                Err(error),
                Ok(()),
                &mut sink,
            )
            .await;
            drop(sink);
            drop(harness_sink);
            drop(renderer_sink);
            drop(process_run_lease);
            return result.map(|summary| {
                SingleRunOutcome::Turn(summary.with_admission_revision(admission_revision))
            });
        }
        let agent_context = if let Some(context) = provided_agent_context {
            if turn_run_control.is_none() {
                *turn_run_control = Some(request.run_control.clone());
            }
            Some(context)
        } else if self.shared_run.is_some() {
            *turn_run_control = Some(request.run_control.clone());
            None
        } else if let Some(confirmation) = root_confirmation {
            let execution = match self
                .agent_runtime()?
                .begin_root_with_run_service(
                    &session_context,
                    Arc::clone(&turn_config),
                    confirmation,
                    request.run_control.clone(),
                    Arc::clone(self),
                )
                .await
            {
                Ok(execution) => execution,
                Err(error) => {
                    let result = finish_admitted_run_with_terminal_fanout(
                        &self.store,
                        session_id,
                        admission_id,
                        protocol_turn_id,
                        &request.run_control,
                        Err(AppRunError::Message(error)),
                        Ok(()),
                        &mut sink,
                    )
                    .await;
                    drop(sink);
                    drop(harness_sink);
                    drop(renderer_sink);
                    drop(process_run_lease);
                    return result.map(|summary| {
                        SingleRunOutcome::Turn(summary.with_admission_revision(admission_revision))
                    });
                }
            };
            let admitted_turn_control = execution.run_control();
            let context = execution.context.clone();
            *root_agent_execution = Some(execution);
            *turn_run_control = Some(admitted_turn_control);
            Some(context)
        } else {
            None
        };
        let Some(admitted_run_control) = turn_run_control.clone() else {
            let result = finish_admitted_run_with_terminal_fanout(
                &self.store,
                session_id,
                admission_id,
                protocol_turn_id,
                &request.run_control,
                Err(AppRunError::Message(
                    "admitted turn did not retain a run control".to_string(),
                )),
                Ok(()),
                &mut sink,
            )
            .await;
            drop(sink);
            drop(harness_sink);
            drop(renderer_sink);
            drop(process_run_lease);
            return result.map(|summary| {
                SingleRunOutcome::Turn(summary.with_admission_revision(admission_revision))
            });
        };
        admitted_run_control.inherit_effect_authority(&request.run_control);
        if root_agent_execution.is_some() {
            admitted_run_control.share_root_grants(&request.run_control);
        }
        request.run_control = admitted_run_control;
        if let Some(route) = &self.hub_route {
            route.bind_run_control(request.run_control.token());
        }
        let heartbeat_stop = CancellationToken::new();
        let heartbeat_repo = self.store.session_repo();
        let heartbeat_admission_id = admission_id.clone();
        let heartbeat_run_control = request.run_control.clone();
        let heartbeat_agent_context = agent_context.clone();
        let heartbeat_root_admission_owner = root_admission_owner.clone();
        let heartbeat_task = spawn_run_admission_heartbeat(
            session_id,
            admission_id.clone(),
            request.run_control.clone(),
            heartbeat_stop.clone(),
            Duration::from_millis(RUN_ADMISSION_HEARTBEAT_INTERVAL_MS),
            move || {
                let repo = heartbeat_repo.clone();
                let admission_id = heartbeat_admission_id.clone();
                let run_control = heartbeat_run_control.clone();
                let agent_context = heartbeat_agent_context.clone();
                let root_admission_owner = heartbeat_root_admission_owner.clone();
                async move {
                    renew_admitted_run_lease_with_terminal_cancel(
                        repo,
                        session_id,
                        admission_id,
                        protocol_turn_id,
                        root_admission_owner,
                        run_control,
                        agent_context,
                    )
                    .await
                }
            },
        );
        let turn_context = Arc::new(RuntimeTurnContext {
            turn_id: protocol_turn_id,
            admission_id: admission_id.clone(),
            mode,
            policy: turn_policy,
            config: Arc::clone(&turn_config),
            goal: admitted_goal,
            current_time: resumed_turn_time
                .unwrap_or_else(crate::context::current_time::CurrentTimeSnapshot::now),
        });
        let admitted_result: Result<AgentRunOutcome, AppRunError> =
            run_admitted_inner_with_cancel_grace(&request.run_control, async {
                if let Some(shared) = self
                    .shared_run
                    .as_ref()
                    .filter(|shared| shared.resume.is_none())
                {
                    self.store.session_repo().bind_shared_run(
                        shared,
                        session_id,
                        protocol_turn_id,
                        admission_id,
                    )?;
                }
                if let Some(context) = agent_context.as_ref() {
                    context
                        .bind_durable_turn_owner(admission_id, protocol_turn_id, admission_revision)
                        .map_err(AppRunError::Message)?;
                }
                if let Some(context) = agent_context
                    .as_ref()
                    .filter(|context| context.is_sub_agent())
                {
                    // Publish Running only after the durable session admission
                    // exists. PendingInit mail can therefore be committed without
                    // racing a not-yet-created active turn.
                    context
                        .mark_durable_turn_admitted()
                        .map_err(AppRunError::Message)?;
                }
                if let Some(adoption) = request.session_access_mode_adoption.as_ref() {
                    adoption
                        .adopt(session_id, session_context.session.access_mode)
                        .await
                        .map_err(AppRunError::Message)?;
                }
                let active_run = self
                    .store
                    .active_runs()
                    .try_start(session_id, request.run_control.clone())?;
                active_run.set_turn_target(protocol_turn_id, admission.admission_revision)?;
                sink.emit_committed(crate::session::RunEvent::SessionStarted {
                    session_id,
                    title: session_context.session.title.clone(),
                })?;

                if let Some(user_turn) = initial_user_turn.as_ref() {
                    sink.emit_committed(crate::session::RunEvent::UserTurnStored {
                        session_id,
                        turn: Box::new(user_turn.clone()),
                    })?;
                } else if agent_context.is_none() {
                    let context = self.context_manager(session_id, false).await?;
                    if !context.has_model_context() {
                        return Err(AppRunError::Message(
                        "cannot resume a session without a prompt or active canonical model context"
                            .to_string(),
                    ));
                    }
                }

                let context = self
                    .context_manager(
                        session_id,
                        agent_context.is_some() && initial_user_turn.is_none(),
                    )
                    .await?;
                let mut tree_confirmation = agent_context
                    .as_ref()
                    .map(crate::app::AgentRunContext::confirmation_prompt);
                let active_prompt: &mut dyn ConfirmationPrompt = match tree_confirmation.as_mut() {
                    Some(confirmation) => confirmation,
                    None => prompt,
                };
                let summary = self
                    .agent_loop
                    .run_inner(
                        AgentRunRequest {
                            session: session_context,
                            turn: turn_context,
                            context,
                            run_control: request.run_control.clone(),
                            agent_context: agent_context.clone(),
                            initial_user_history_item_id,
                        },
                        active_prompt,
                        &mut sink,
                    )
                    .await?;
                drop(active_run);
                Ok(summary)
            })
            .await;
        let renderer_finish_required = matches!(admitted_result, Ok(AgentRunOutcome::Completed(_)));
        heartbeat_stop.cancel();
        let heartbeat_result = match heartbeat_task {
            Ok(task) => task.stop_and_wait().await,
            Err(error) => Err(error),
        };
        let admitted_result = match admitted_result {
            Ok(AgentRunOutcome::Completed(summary)) => Ok(summary),
            Ok(AgentRunOutcome::Yielded(proposal)) => {
                if heartbeat_result.is_ok() && !request.run_control.is_cancelled() {
                    if let Some(reservation) = request.run_control.begin_tool_effect_commit() {
                        let checkpoint = self.store.session_repo().checkpoint_shared_run(
                            self.shared_run
                                .as_ref()
                                .expect("shared outcome requires shared context"),
                            session_id,
                            protocol_turn_id,
                            admission_id,
                            proposal,
                        );
                        drop(reservation);
                        match checkpoint {
                            Ok(yielded) => {
                                drop(sink);
                                drop(harness_sink);
                                drop(renderer_sink);
                                drop(process_run_lease);
                                return Ok(SingleRunOutcome::Yielded(yielded));
                            }
                            Err(error) => Err(AppRunError::from(error)),
                        }
                    } else {
                        Err(AppRunError::Message(
                            "shared yield was stopped before checkpoint commit".into(),
                        ))
                    }
                } else {
                    Err(AppRunError::Message(
                        "shared yield requires a live owner through checkpoint commit".into(),
                    ))
                }
            }
            Err(error) => Err(error),
        };
        let result = finish_admitted_run_with_terminal_fanout(
            &self.store,
            session_id,
            admission_id,
            protocol_turn_id,
            &request.run_control,
            admitted_result,
            heartbeat_result,
            &mut sink,
        )
        .await;
        drop(sink);
        drop(harness_sink);
        drop(renderer_sink);
        if renderer_finish_required
            && let Ok(summary) = result.as_ref()
            && let Err(error) = renderer.finish(summary)
        {
            eprintln!(
                "warning: durable run {session_id} settled but its renderer could not finish: {error}"
            );
        }
        if renderer_finish_required
            && result.is_ok()
            && should_generate_session_title
            && let Some(title) = derive_session_title(&prepared.prompt)
        {
            let _ = self
                .session_service
                .update_session_title(session_id, title)
                .await;
        }
        drop(process_run_lease);
        result.map(|summary| {
            SingleRunOutcome::Turn(summary.with_admission_revision(admission_revision))
        })
    }

    async fn session_id_for_goal_slash_control(
        &self,
        selector: &SessionSelector,
    ) -> Result<Option<crate::session::SessionId>, AppRunError> {
        match selector {
            SessionSelector::ById(session_id) => Ok(Some(*session_id)),
            SessionSelector::Latest => Ok(self
                .store
                .session_repo()
                .latest_session(self.workspace.project_id)
                .await?
                .map(|session| session.id)),
            SessionSelector::New => Ok(None),
        }
    }

    async fn execute_goal_slash_control(
        &self,
        session_id: crate::session::SessionId,
        command: GoalSlashCommand,
        expected_active_turn: ActiveTurnExpectation,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        match command {
            GoalSlashCommand::Get => {
                self.execute_session_goal_get(SessionGoalGetRequest { session_id }, renderer)
                    .await
            }
            GoalSlashCommand::Clear => {
                let ActiveTurnExpectation::Idle {
                    latest_turn_id,
                    revision,
                } = expected_active_turn
                else {
                    return Err(AppRunError::Message(
                        "goal mutation requires a captured idle session owner".to_string(),
                    ));
                };
                let result = ThreadGoalClearResult {
                    thread_id: session_id,
                    cleared: self
                        .store
                        .session_repo()
                        .delete_thread_goal_at_idle_expectation(
                            session_id,
                            latest_turn_id,
                            revision,
                        )
                        .await?,
                };
                renderer.render_thread_goal_clear(&result)?;
                Ok(())
            }
            GoalSlashCommand::SetStatus(status) => {
                let ActiveTurnExpectation::Idle {
                    latest_turn_id,
                    revision,
                } = expected_active_turn
                else {
                    return Err(AppRunError::Message(
                        "goal mutation requires a captured idle session owner".to_string(),
                    ));
                };
                let goal = self
                    .store
                    .session_repo()
                    .update_thread_goal_status_at_idle_expectation(
                        session_id,
                        status,
                        latest_turn_id,
                        revision,
                    )
                    .await?;
                renderer.render_thread_goal_set(&ThreadGoalSetResult { goal })?;
                Ok(())
            }
            GoalSlashCommand::SetObjective(_) => unreachable!("objective goal slash starts a run"),
        }
    }

    async fn session_settings_for_selector(
        &self,
        selector: &SessionSelector,
    ) -> Result<Option<SessionRecord>, AppRunError> {
        Ok(self
            .session_service
            .resolve_session_for_workspace(selector, &self.workspace)
            .await?)
    }

    async fn execute_session_list(
        &self,
        request: SessionListRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let sessions = self
            .store
            .session_repo()
            .list_sessions(request.project_id, request.limit)
            .await?;
        renderer.render_session_list(&sessions)?;
        Ok(())
    }

    async fn execute_session_loaded(
        &self,
        request: SessionLoadedRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let loaded = self
            .session_service
            .loaded_sessions(request.project_id, request.limit, request.include_archived)
            .await?;
        renderer.render_loaded_sessions(&loaded)?;
        Ok(())
    }

    async fn execute_session_search(
        &self,
        request: SessionSearchRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let sessions = self
            .session_service
            .search_sessions(
                request.project_id,
                &request.query,
                request.limit,
                request.include_archived,
            )
            .await?;
        renderer.render_session_list(&sessions)?;
        Ok(())
    }

    async fn execute_session_archive(
        &self,
        request: SessionArchiveRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let session = self
            .session_service
            .set_session_archived(request.session_id, request.archived)
            .await?;
        renderer.render_session_list(std::slice::from_ref(&session))?;
        Ok(())
    }

    async fn execute_session_interrupt(
        &self,
        request: SessionInterruptRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        if matches!(
            self.cancel_exact_root_execution(
                request.session_id,
                request.expected_turn_id,
                request.expected_admission_revision,
            )
            .await?,
            ExactRootExecutionStopOutcome::TargetChanged
        ) {
            return Err(AppRunError::Message(format!(
                "session {} no longer owns the captured root turn {}",
                request.session_id, request.expected_turn_id
            )));
        }
        let session = self.session_service.get_session(request.session_id).await?;
        renderer.render_session_list(std::slice::from_ref(&session))?;
        Ok(())
    }

    async fn execute_session_goal_get(
        &self,
        request: SessionGoalGetRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        self.store
            .session_repo()
            .get_session(request.session_id)
            .await?;
        let result = ThreadGoalGetResult {
            goal: self
                .store
                .session_repo()
                .get_thread_goal(request.session_id)
                .await?,
        };
        renderer.render_thread_goal_get(&result)?;
        Ok(())
    }

    async fn execute_session_goal_set(
        &self,
        request: SessionGoalSetRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        if request.objective.is_none() && request.status.is_none() && request.token_budget.is_none()
        {
            return Err(AppRunError::Message(
                "session goal set requires objective, --status, --token-budget, or --clear-token-budget".to_string(),
            ));
        }
        if let Some(objective) = request.objective.as_deref() {
            validate_thread_goal_objective(objective.trim()).map_err(AppRunError::Message)?;
        }
        let ActiveTurnExpectation::Idle {
            latest_turn_id,
            revision,
        } = request.expected_active_turn
        else {
            return Err(AppRunError::Message(
                "goal mutation requires a captured idle session owner".to_string(),
            ));
        };
        let goal = self
            .store
            .session_repo()
            .set_thread_goal_at_idle_expectation(
                request.session_id,
                request.objective.as_deref(),
                request.status,
                request.token_budget,
                latest_turn_id,
                revision,
            )
            .await?
            .ok_or_else(|| {
                AppRunError::Message(format!(
                    "session {} has no goal to update",
                    request.session_id
                ))
            })?;
        let result = ThreadGoalSetResult { goal };
        renderer.render_thread_goal_set(&result)?;
        Ok(())
    }

    async fn execute_session_goal_clear(
        &self,
        request: SessionGoalClearRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let ActiveTurnExpectation::Idle {
            latest_turn_id,
            revision,
        } = request.expected_active_turn
        else {
            return Err(AppRunError::Message(
                "goal mutation requires a captured idle session owner".to_string(),
            ));
        };
        let result = ThreadGoalClearResult {
            thread_id: request.session_id,
            cleared: self
                .store
                .session_repo()
                .delete_thread_goal_at_idle_expectation(
                    request.session_id,
                    latest_turn_id,
                    revision,
                )
                .await?,
        };
        renderer.render_thread_goal_clear(&result)?;
        Ok(())
    }

    async fn execute_session_idle_admission(
        &self,
        request: SessionIdleAdmissionRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let admission = self
            .session_service
            .evaluate_idle_turn_admission(request.session_id, request.pending_trigger_turn)
            .await?;
        renderer.render_session_idle_turn_admission(&admission)?;
        Ok(())
    }

    async fn execute_session_settings_update(
        &self,
        request: SessionSettingsUpdateRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let update = if session_settings_request_is_access_only(&request) {
            self.session_service
                .update_root_session_access_mode(
                    request.session_id,
                    request
                        .access_mode
                        .expect("access-only request must contain an access mode"),
                )
                .await?
        } else {
            self.session_service
                .update_session_settings(
                    request.session_id,
                    SessionSettingsPatch {
                        cwd: request.cwd,
                        model: request.model,
                        base_url: request.base_url,
                        access_mode: request.access_mode,
                        provider_connection: request.provider_connection,
                        reset_model_parameters: request.reset_model_parameters,
                        temperature: request.temperature,
                        top_p: request.top_p,
                        top_k: request.top_k,
                        context_window: None,
                        max_output_tokens: request.max_output_tokens,
                    },
                )
                .await?
        };
        renderer.render_session_list(std::slice::from_ref(&update.session))?;
        Ok(())
    }

    async fn execute_session_title_update(
        &self,
        request: SessionTitleUpdateRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let update = self
            .session_service
            .update_session_title(request.session_id, request.title)
            .await?;
        renderer.render_session_list(std::slice::from_ref(&update.session))?;
        Ok(())
    }

    async fn execute_session_show(
        &self,
        request: SessionShowRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let page = self
            .session_service
            .canonical_history_page(request.session_id, 0, DEFAULT_SESSION_SHOW_LIMIT)
            .await?;
        if page.items.is_empty() {
            return Err(AppRunError::Message(
                "cannot show session because canonical protocol history is empty".to_string(),
            ));
        }
        renderer.render_session_history_page(&page)?;
        Ok(())
    }

    async fn execute_session_history(
        &self,
        request: SessionHistoryRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let page = self
            .session_service
            .canonical_history_page(request.session_id, request.offset, request.limit)
            .await?;
        renderer.render_session_history_page(&page)?;
        Ok(())
    }

    async fn execute_session_turns(
        &self,
        request: SessionTurnsRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let page = self
            .session_service
            .canonical_turn_page(request.session_id, request.offset, request.limit)
            .await?;
        renderer.render_session_turn_page(&page)?;
        Ok(())
    }

    async fn execute_session_events(
        &self,
        request: SessionEventsRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let page = self
            .session_service
            .canonical_runtime_event_page(request.session_id, request.offset, request.limit)
            .await?;
        renderer.render_session_runtime_event_page(&page)?;
        Ok(())
    }

    async fn execute_session_read(
        &self,
        request: SessionReadRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let read = self
            .session_service
            .canonical_session_read(
                request.session_id,
                request.history_offset,
                request.history_limit,
                request.turn_offset,
                request.turn_limit,
            )
            .await?;
        renderer.render_session_read(&read)?;
        Ok(())
    }

    async fn execute_session_rejoin(
        &self,
        request: SessionRejoinRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let rejoin = self
            .session_service
            .rejoin_running_session(
                request.session_id,
                request.history_offset,
                request.history_limit,
                request.turn_offset,
                request.turn_limit,
            )
            .await?;
        renderer.render_session_rejoin(&rejoin)?;
        Ok(())
    }

    async fn execute_session_rollback(
        &self,
        request: SessionRollbackRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        self.session_service
            .rollback_session(request.session_id, request.num_turns)
            .await?;
        let read = self
            .session_service
            .canonical_session_read(
                request.session_id,
                request.history_offset,
                request.history_limit,
                request.turn_offset,
                request.turn_limit,
            )
            .await?;
        renderer.render_session_read(&read)?;
        Ok(())
    }

    async fn execute_session_fork(
        &self,
        request: SessionForkRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let fork = self
            .session_service
            .fork_session(request.source_session_id, request.title)
            .await?;
        let read = self
            .session_service
            .canonical_session_read(
                fork.forked_session.id,
                request.history_offset,
                request.history_limit,
                request.turn_offset,
                request.turn_limit,
            )
            .await?;
        renderer.render_session_read(&read)?;
        Ok(())
    }

    async fn execute_session_steer(
        &self,
        request: SessionSteerRequest,
        renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        if request.prompt.trim().is_empty() {
            return Err(AppRunError::Message(
                "active-turn steer prompt must not be empty".to_string(),
            ));
        }
        let image_parts = load_image_attachments(&request.cwd, &request.image_paths)?;
        self.store_active_turn_steer_from_parts(request, image_parts, None, renderer)
            .await
    }

    async fn store_active_turn_steer_from_parts(
        &self,
        request: SessionSteerRequest,
        image_parts: Vec<ImagePart>,
        source_label: Option<String>,
        _renderer: &mut dyn EventRenderer,
    ) -> Result<(), AppRunError> {
        let (active_turn_id, admission_revision) = match request.expected_active_turn {
            ActiveTurnExpectation::Turn { turn_id, revision } => (turn_id, revision),
            ActiveTurnExpectation::Idle { .. } => {
                return Err(AppRunError::Message(format!(
                    "session {} was captured as idle and cannot be steered",
                    request.session_id
                )));
            }
        };
        let mut items = Vec::new();
        if !request.prompt.trim().is_empty() {
            items.push(UserInputItem::Text {
                text: request.prompt.clone(),
            });
        }
        items.extend(
            image_parts
                .into_iter()
                .map(|image| UserInputItem::Image { image }),
        );
        let mut additional_context = BTreeMap::new();
        additional_context.insert(
            "moyai.surface".to_string(),
            AdditionalContextEntry {
                value: source_label.unwrap_or_else(|| "session steer".to_string()),
                kind: AdditionalContextKind::Application,
            },
        );
        additional_context.insert(
            "moyai.cwd".to_string(),
            AdditionalContextEntry {
                value: request.cwd.to_string(),
                kind: AdditionalContextKind::Application,
            },
        );
        self.session_service
            .store_active_turn_steer(
                request.session_id,
                admission_revision,
                &SteerTurn {
                    expected_turn_id: active_turn_id,
                    items,
                    additional_context,
                    client_user_message_id: request.client_user_message_id.clone(),
                },
            )
            .await?;
        Ok(())
    }
}

fn session_settings_request_is_access_only(request: &SessionSettingsUpdateRequest) -> bool {
    request.access_mode.is_some()
        && request.cwd.is_none()
        && request.model.is_none()
        && request.base_url.is_none()
        && request.provider_connection.is_none()
        && !request.reset_model_parameters
        && request.temperature.is_none()
        && request.top_p.is_none()
        && request.top_k.is_none()
        && request.max_output_tokens.is_none()
}

async fn renew_admitted_run_lease_with_terminal_cancel(
    repo: crate::storage::SqliteSessionRepository,
    session_id: crate::session::SessionId,
    admission_id: AdmissionId,
    turn_id: crate::protocol::TurnId,
    root_admission_owner: Option<RunControl>,
    run_control: RunControl,
    agent_context: Option<crate::app::AgentRunContext>,
) -> Result<RunAdmissionLeaseRenewalOutcome, crate::error::StorageError> {
    let outcome = repo
        .renew_admitted_run_lease(session_id, admission_id, turn_id)
        .await?;
    match &outcome {
        RunAdmissionLeaseRenewalOutcome::Renewed => {}
        RunAdmissionLeaseRenewalOutcome::InterruptRequested(cause) => {
            if let Some(root_admission_owner) = root_admission_owner.as_ref() {
                commit_root_admission_stop_from_durable_request(root_admission_owner)?;
            }
            run_control.request_cancel(RunCancellationCause::Interruption(*cause));
            if *cause == crate::protocol::TurnInterruptionCause::AgentInterrupted
                && let Some(agent_context) = agent_context.as_ref()
            {
                agent_context.schedule_cancelled_worker_abort();
            }
        }
        RunAdmissionLeaseRenewalOutcome::StopFenced(outcome) => {
            classify_run_control_for_terminal_outcome(&run_control, outcome);
            if let Some(agent_context) = agent_context {
                let _ = agent_context.cancel_for_durable_terminal();
            }
        }
        RunAdmissionLeaseRenewalOutcome::Terminal(terminal)
            if terminal.session_status() == SessionStatus::Completed => {}
        RunAdmissionLeaseRenewalOutcome::Terminal(_) => {
            run_control.supersede();
            if let Some(agent_context) = agent_context {
                let _ = agent_context.cancel_for_durable_terminal();
            }
        }
        RunAdmissionLeaseRenewalOutcome::SupersededOrExpired => {
            run_control.supersede();
        }
    }
    Ok(outcome)
}

fn commit_root_admission_stop_from_durable_request(
    root_admission_owner: &RunControl,
) -> Result<(), crate::error::StorageError> {
    match root_admission_owner.seal_root_admission_for_stop() {
        RootAdmissionStopSealOutcome::Acquired(plan) => {
            if root_admission_owner.commit_root_admission_stop_seal(plan.seal_id) {
                Ok(())
            } else {
                Err(crate::error::StorageError::Message(
                    "the durable exact root Stop request lost its admission seal before commit"
                        .to_string(),
                ))
            }
        }
        RootAdmissionStopSealOutcome::AlreadySealed
        | RootAdmissionStopSealOutcome::RejectedClosed => Ok(()),
        RootAdmissionStopSealOutcome::SequenceExhausted => {
            Err(crate::error::StorageError::Message(
                "root Stop admission seal identity was exhausted while applying a durable request"
                    .to_string(),
            ))
        }
    }
}

fn classify_run_control_for_terminal_outcome(
    run_control: &RunControl,
    outcome: &crate::protocol::TurnTerminalOutcome,
) {
    match outcome {
        crate::protocol::TurnTerminalOutcome::Completed => {
            run_control.supersede();
        }
        crate::protocol::TurnTerminalOutcome::Interrupted { cause } => {
            run_control.request_cancel(RunCancellationCause::Interruption(*cause));
        }
        crate::protocol::TurnTerminalOutcome::Failed { error } => {
            run_control.request_cancel(RunCancellationCause::Failure(error.clone()));
        }
    }
}

struct RunAdmissionHeartbeatTask {
    executor: LocalTaskExecutor,
    task: Option<OwnedTaskHandle>,
    result: tokio::sync::oneshot::Receiver<Result<(), crate::error::StorageError>>,
    session_id: crate::session::SessionId,
    admission_id: AdmissionId,
}

impl RunAdmissionHeartbeatTask {
    async fn stop_and_wait(mut self) -> Result<(), crate::error::StorageError> {
        let result = match tokio::time::timeout(GRACEFUL_TASK_ABORT_TIMEOUT, &mut self.result).await
        {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(crate::error::StorageError::Message(format!(
                "run admission heartbeat worker stopped without a result for session {} admission {}",
                self.session_id, self.admission_id
            ))),
            Err(_) => Err(crate::error::StorageError::Message(format!(
                "run admission heartbeat worker exceeded the {} ms cancellation grace period for session {} admission {}",
                GRACEFUL_TASK_ABORT_TIMEOUT.as_millis(),
                self.session_id,
                self.admission_id
            ))),
        };

        // The heartbeat owns a durable lease mutation path. Do not let the outer run settle until
        // that whole worker has been dropped, even when it already sent its result or ignored the
        // cooperative stop token.
        if let Some(task) = self.task.take() {
            task.abort_and_wait().await;
        }
        drop(self.executor);
        result
    }
}

fn spawn_run_admission_heartbeat<Renew, RenewFuture>(
    session_id: crate::session::SessionId,
    admission_id: AdmissionId,
    run_control: RunControl,
    heartbeat_stop: CancellationToken,
    heartbeat_interval: Duration,
    renew: Renew,
) -> Result<RunAdmissionHeartbeatTask, crate::error::StorageError>
where
    Renew: FnMut() -> RenewFuture + Send + 'static,
    RenewFuture: Future<Output = Result<RunAdmissionLeaseRenewalOutcome, crate::error::StorageError>>
        + 'static,
{
    // Permission surfaces intentionally wait for a human through a synchronous confirmation
    // boundary. Keep lease renewal off the foreground executor so a current-thread runtime can
    // remain blocked for an arbitrary confirmation interval without forfeiting run ownership.
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let worker_admission_id = admission_id.clone();
    let control_on_failure = run_control.clone();
    let executor = LocalTaskExecutor::new("moyai-run-admission-heartbeat").map_err(|error| {
        let error = crate::error::StorageError::Message(format!(
            "failed to start run admission heartbeat executor for session {session_id} admission {admission_id}: {error}"
        ));
        record_heartbeat_failure(&run_control, error.to_string());
        error
    })?;
    let task = executor
        .spawn(0, move || async move {
            let heartbeat = maintain_run_admission_lease(
                session_id,
                worker_admission_id.clone(),
                heartbeat_stop,
                heartbeat_interval,
                renew,
            );
            let result = match AssertUnwindSafe(heartbeat).catch_unwind().await {
                Ok(result) => result,
                Err(payload) => {
                    let message = payload
                        .downcast_ref::<&str>()
                        .map(|message| (*message).to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "non-string panic payload".to_string());
                    Err(crate::error::StorageError::Message(format!(
                        "run admission heartbeat panicked for session {session_id} admission {worker_admission_id}: {message}"
                    )))
                }
            };
            if let Err(error) = &result {
                record_heartbeat_failure(&control_on_failure, error.to_string());
            }
            let _ = result_tx.send(result);
        })
        .map_err(|error| {
            let error = crate::error::StorageError::Message(format!(
                "failed to spawn run admission heartbeat worker for session {session_id} admission {admission_id}: {error}"
            ));
            record_heartbeat_failure(&run_control, error.to_string());
            error
        })?;
    Ok(RunAdmissionHeartbeatTask {
        executor,
        task: Some(task),
        result: result_rx,
        session_id,
        admission_id,
    })
}

fn record_heartbeat_failure(run_control: &RunControl, message: String) {
    // Root controls route Failure through AgentControl synchronously. Child and standalone
    // controls intentionally keep the exact-owner first-writer behavior in RunControl.
    run_control.fail(message);
}

async fn maintain_run_admission_lease<Renew, RenewFuture>(
    session_id: crate::session::SessionId,
    admission_id: AdmissionId,
    heartbeat_stop: CancellationToken,
    heartbeat_interval: Duration,
    mut renew: Renew,
) -> Result<(), crate::error::StorageError>
where
    Renew: FnMut() -> RenewFuture,
    RenewFuture:
        Future<Output = Result<RunAdmissionLeaseRenewalOutcome, crate::error::StorageError>>,
{
    loop {
        tokio::select! {
            biased;
            _ = heartbeat_stop.cancelled() => return Ok(()),
            _ = tokio::time::sleep(heartbeat_interval) => {
                match renew().await? {
                    RunAdmissionLeaseRenewalOutcome::Renewed => {}
                    RunAdmissionLeaseRenewalOutcome::InterruptRequested(_) => return Ok(()),
                    RunAdmissionLeaseRenewalOutcome::StopFenced(_) => return Ok(()),
                    RunAdmissionLeaseRenewalOutcome::Terminal(_) => return Ok(()),
                    RunAdmissionLeaseRenewalOutcome::SupersededOrExpired => {
                        return Err(crate::error::StorageError::Message(format!(
                        "run admission {admission_id} lost its lease for session {session_id}"
                        )));
                    }
                }
            }
        }
    }
}

async fn finish_admitted_run(
    store: &StoreBundle,
    session_id: crate::session::SessionId,
    admission_id: AdmissionId,
    protocol_turn_id: crate::protocol::TurnId,
    run_control: &RunControl,
    admitted_result: Result<RunSummary, AppRunError>,
    heartbeat_result: Result<(), crate::error::StorageError>,
) -> Result<RunSummary, AppRunError> {
    let admitted_result = admitted_result.and_then(|summary| {
        if summary.session_id() != session_id || summary.turn_id() != protocol_turn_id {
            return Err(AppRunError::Message(format!(
                "admitted run summary identity mismatch: expected session {session_id} turn {protocol_turn_id}, got session {} turn {}",
                summary.session_id(),
                summary.turn_id()
            )));
        }
        Ok(summary)
    });
    let admitted_result = match heartbeat_result {
        Ok(()) => admitted_result,
        Err(heartbeat_error) => match admitted_result {
            Ok(_summary) => {
                match durable_run_summary_for_turn(store, session_id, protocol_turn_id).await {
                    Ok(Some(durable)) => {
                        // The exact turn's durable terminal is authoritative for every typed
                        // outcome. Heartbeat cleanup cannot turn Interrupted or Failed back into
                        // an operational transport error any more than it can reverse Completed.
                        Ok(durable)
                    }
                    Ok(_) => Err(AppRunError::Storage(heartbeat_error)),
                    Err(authority_error) => Err(AppRunError::Message(format!(
                        "run admission heartbeat failed: {heartbeat_error}; additionally failed to verify durable terminal truth: {authority_error}"
                    ))),
                }
            }
            Err(run_error) => Err(AppRunError::Message(format!(
                "{run_error}; additionally the run admission heartbeat failed: {heartbeat_error}"
            ))),
        },
    };
    if let Err(error) = &admitted_result {
        classify_run_error(run_control, error);
    }
    let settled = settle_admitted_run_result(
        store,
        session_id,
        admission_id,
        protocol_turn_id,
        run_control.cause(),
        admitted_result,
    )
    .await;
    if settled
        .as_ref()
        .is_ok_and(|summary| summary.status() == SessionStatus::Completed)
    {
        run_control.seal_success();
    }
    let released = store
        .session_repo()
        .release_stopped_run_admission(session_id, admission_id)
        .await;
    reconcile_admitted_run_release(settled, released, admission_id)
}

#[allow(clippy::too_many_arguments)]
async fn finish_admitted_run_with_terminal_fanout<S: RunEventSink + ?Sized>(
    store: &StoreBundle,
    session_id: crate::session::SessionId,
    admission_id: AdmissionId,
    protocol_turn_id: crate::protocol::TurnId,
    run_control: &RunControl,
    admitted_result: Result<RunSummary, AppRunError>,
    heartbeat_result: Result<(), crate::error::StorageError>,
    sink: &mut ProtocolRecordingSink<'_, S>,
) -> Result<RunSummary, AppRunError> {
    let result = finish_admitted_run(
        store,
        session_id,
        admission_id,
        protocol_turn_id,
        run_control,
        admitted_result,
        heartbeat_result,
    )
    .await;
    if sink.committed_terminal_fanout_attempted() {
        return result;
    }

    let durable_summary = match result.as_ref() {
        Ok(summary) => Some(summary.clone()),
        Err(_) => match durable_run_summary_for_turn(store, session_id, protocol_turn_id).await {
            Ok(summary) => summary,
            Err(error) => {
                eprintln!(
                    "warning: admitted turn {protocol_turn_id} settled but its terminal fanout could not reload durable truth: {error}"
                );
                None
            }
        },
    };
    if let Some(summary) = durable_summary {
        let event = crate::session::RunEvent::TurnTerminal {
            session_id,
            terminal: Box::new(summary.into_terminal()),
        };
        if let Err(error) = sink.emit_committed(event) {
            // Durable state already won. The runtime-event publisher and harness recorder run
            // before the fallible renderer, and clients also receive the typed RunSummary.
            eprintln!(
                "warning: durable terminal for admitted turn {protocol_turn_id} could not reach every live renderer: {error}"
            );
        }
    }
    result
}

/// Owns the potentially non-cooperative agent loop inside the durable admitted-run boundary.
///
/// The outer `RunService` future retains the exact session/admission/turn identities and therefore
/// remains responsible for `finish_admitted_run_with_terminal_fanout`. Cancellation first gives
/// the inner loop the same short cooperative grace used by Codex tasks. If it does not return, the
/// pinned inner future is dropped here; the outer owner then commits the already-classified typed
/// terminal instead of relying on the cancelled future's cleanup tail.
async fn run_admitted_inner_with_cancel_grace<F, T, E>(
    run_control: &RunControl,
    inner: F,
) -> Result<T, AppRunError>
where
    F: Future<Output = Result<T, E>>,
    AppRunError: From<E>,
{
    let cancel = run_control.token();
    tokio::pin!(inner);
    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            let stopped_cooperatively =
                tokio::time::timeout(GRACEFUL_TASK_ABORT_TIMEOUT, &mut inner)
                    .await
                    .is_ok();
            let disposition = if stopped_cooperatively {
                "stopped during"
            } else {
                "exceeded"
            };
            Err(AppRunError::Message(format!(
                "admitted run {disposition} the {} ms cancellation grace period",
                GRACEFUL_TASK_ABORT_TIMEOUT.as_millis()
            )))
        },
        result = &mut inner => {
            if run_control.cause().is_some() {
                Err(AppRunError::Message(
                    "admitted run completed after cancellation had already won terminal ownership"
                        .to_string(),
                ))
            } else {
                result.map_err(AppRunError::from)
            }
        },
    }
}

pub(crate) fn classify_run_error(run_control: &RunControl, error: &AppRunError) {
    let cause = if matches!(error, AppRunError::Agent(AgentError::RunSuperseded { .. })) {
        RunCancellationCause::Superseded
    } else {
        RunCancellationCause::Failure(error.to_string())
    };
    let _ = run_control.request_cancel(cause);
}

fn reconcile_admitted_run_release(
    settled: Result<RunSummary, AppRunError>,
    released: Result<bool, crate::error::StorageError>,
    admission_id: AdmissionId,
) -> Result<RunSummary, AppRunError> {
    match (settled, released) {
        (result, Ok(_)) => result,
        (Ok(summary), Err(release_error)) => {
            eprintln!(
                "warning: durable run {} settled as {}, but admission {admission_id} could not be released: {release_error}",
                summary.session_id(),
                summary.status().key(),
            );
            Ok(summary)
        }
        (Err(run_error), Err(release_error)) => Err(AppRunError::Message(format!(
            "{run_error}; additionally failed to release run admission {admission_id}: {release_error}"
        ))),
    }
}

async fn settle_admitted_run_result(
    store: &StoreBundle,
    session_id: crate::session::SessionId,
    admission_id: AdmissionId,
    protocol_turn_id: crate::protocol::TurnId,
    cancellation_cause: Option<RunCancellationCause>,
    result: Result<RunSummary, AppRunError>,
) -> Result<RunSummary, AppRunError> {
    let Err(error) = result else {
        return result;
    };
    if matches!(cancellation_cause, Some(RunCancellationCause::Superseded)) {
        if let Some(summary) = durable_run_summary_for_turn(store, session_id, protocol_turn_id)
            .await
            .map_err(|authority_error| {
                AppRunError::Message(format!(
                    "{error}; additionally failed to verify durable terminal truth after supersession: {authority_error}"
                ))
            })?
        {
            return Ok(summary);
        }
        return Err(AppRunError::Agent(AgentError::RunSuperseded {
            session_id,
            admission_id,
        }));
    }
    let terminal = match cancellation_cause {
        Some(RunCancellationCause::Interruption(cause)) => crate::session::DurableTurnTerminal {
            outcome: crate::protocol::TurnTerminalOutcome::Interrupted { cause },
            final_response_id: None,
            tool_call_count: 0,
            failed_tool_count: 0,
            change_count: 0,
            metrics: Default::default(),
        },
        Some(RunCancellationCause::Failure(message)) => crate::session::DurableTurnTerminal {
            outcome: crate::protocol::TurnTerminalOutcome::Failed { error: message },
            final_response_id: None,
            tool_call_count: 0,
            failed_tool_count: 0,
            change_count: 0,
            metrics: Default::default(),
        },
        Some(RunCancellationCause::Superseded) => unreachable!("handled above"),
        None => crate::session::DurableTurnTerminal {
            outcome: crate::protocol::TurnTerminalOutcome::Failed {
                error: error.to_string(),
            },
            final_response_id: None,
            tool_call_count: 0,
            failed_tool_count: 0,
            change_count: 0,
            metrics: Default::default(),
        },
    };
    let event = crate::session::RunEvent::TurnTerminal {
        session_id,
        terminal: Box::new(terminal),
    };
    let repo = store.session_repo();
    let settlement = repo
        .settle_admitted_turn_with_protocol_event(
            session_id,
            admission_id,
            &event,
            protocol_turn_id,
            None,
            None,
        )
        .await
        .map_err(|cleanup_error| {
            AppRunError::Message(format!(
                "{error}; additionally failed to settle admitted run {admission_id}: {cleanup_error}"
            ))
        })?;
    match settlement {
        crate::storage::session_repo::AdmittedTerminalSettlement::Applied { terminal }
        | crate::storage::session_repo::AdmittedTerminalSettlement::AlreadyTerminalizedBySameAdmission {
            terminal,
        } => {
            // The terminal transaction is the final linearization owner. A committed exact
            // execution interrupt may replace this caller's requested Failure with Interrupted;
            // never fan out or return the stale requested outcome.
            Ok(RunSummary::from_terminal(
                session_id,
                protocol_turn_id,
                terminal,
            ))
        }
        crate::storage::session_repo::AdmittedTerminalSettlement::NotOwned => {
            if let Some(summary) = durable_run_summary_for_turn(store, session_id, protocol_turn_id)
            .await
            .map_err(|authority_error| {
                AppRunError::Message(format!(
                    "{error}; additionally failed to verify durable terminal truth after losing terminalization: {authority_error}"
                ))
            })?
            {
                return Ok(summary);
            }
            Err(error)
        }
    }
}

async fn durable_run_summary_for_turn(
    store: &StoreBundle,
    session_id: crate::session::SessionId,
    protocol_turn_id: crate::protocol::TurnId,
) -> Result<Option<RunSummary>, crate::error::StorageError> {
    let terminal = store
        .session_repo()
        .durable_terminal_for_turn(session_id, protocol_turn_id)
        .await?;
    Ok(terminal.map(|terminal| RunSummary::from_terminal(session_id, protocol_turn_id, terminal)))
}

async fn resolve_session_collaboration_mode(
    session_service: &crate::session::SessionService,
    session_id: crate::session::SessionId,
) -> Result<CollaborationMode, AppRunError> {
    let kind = session_service.collaboration_mode(session_id).await?;
    Ok(CollaborationMode::resolve(kind))
}

fn compose_run_effective_config(
    base_config: ResolvedConfig,
    session_settings: Option<&SessionRecord>,
    config_override: Option<PartialResolvedConfig>,
    request_model: &str,
    request_base_url: &str,
) -> ResolvedConfig {
    let mut effective_config = base_config;
    if let Some(session_settings) = session_settings {
        effective_config =
            crate::session::resolved_config_for_session(&effective_config, session_settings);
    }
    if let Some(patch) = config_override {
        effective_config = apply_config_patch(effective_config, patch);
    }
    if !request_base_url.trim().is_empty() {
        clear_inherited_provider_credentials_for_endpoint_change(
            &mut effective_config.model,
            request_base_url,
        );
        effective_config.model.base_url = request_base_url.to_string();
    }
    if !request_model.trim().is_empty() {
        effective_config.model.model = request_model.to_string();
    }
    effective_config
}

fn clear_inherited_provider_credentials_for_endpoint_change(
    model: &mut ModelConfig,
    next_base_url: &str,
) {
    let same_endpoint = match (
        ProviderEndpoint::parse(&model.base_url),
        ProviderEndpoint::parse(next_base_url),
    ) {
        (Ok(current), Ok(next)) => current == next,
        _ => model.base_url.trim() == next_base_url.trim(),
    };
    if !same_endpoint {
        model.api_key_env = None;
        model.extra_headers.clear();
        model.extra_body_json = None;
    }
}

fn materialize_run_config(
    base_config: ResolvedConfig,
    session_settings: Option<&SessionRecord>,
    input: &RunConfigInput,
) -> ResolvedConfig {
    match input {
        RunConfigInput::Layered {
            model,
            base_url,
            config_override,
        } => compose_run_effective_config(
            base_config,
            session_settings,
            config_override.clone(),
            model,
            base_url,
        ),
        RunConfigInput::Resolved(config) => config.clone(),
    }
}

#[cfg(test)]
fn app_session_model_parameters_are_runtime_inert_fixture_passes() -> bool {
    let mut base = ResolvedConfig::default();
    base.model = ModelConfig {
        temperature: Some(1.0),
        top_p: Some(1.0),
        top_k: Some(8),
        max_output_tokens: 1024,
        ..crate::config::ResolvedConfig::default().model
    };
    let session = SessionRecord {
        id: crate::session::SessionId::new(),
        project_id: crate::session::ProjectId::new(),
        title: "Session".to_string(),
        status: SessionStatus::Completed,
        cwd: Utf8PathBuf::from("C:/workspace"),
        model: base.model.model.clone(),
        base_url: base.model.base_url.clone(),
        access_mode: crate::config::AccessMode::AutoReview,
        provider_connection: None,
        model_parameters: crate::session::SessionModelParameters {
            temperature: Some(0.2),
            top_p: Some(0.8),
            top_k: Some(40),
            context_window: Some(65_536),
            max_output_tokens: Some(4096),
        },
        formal_verification: false,
        session_settings_revision: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
        completed_at_ms: Some(1),
    };

    let effective = crate::session::resolved_config_for_session(&base, &session);
    effective.model.context_window == 65_536
        && effective.model.temperature.is_none()
        && effective.model.top_p.is_none()
        && effective.model.top_k.is_none()
        && effective.model.max_output_tokens == crate::config::DEFAULT_MODEL_MAX_OUTPUT_TOKENS
}

#[cfg(test)]
fn app_config_override_wins_over_session_settings_fixture_passes() -> bool {
    let mut base = ResolvedConfig::default();
    base.model.model = "base-model".to_string();
    base.model.base_url = "http://base:1234".to_string();
    base.model.max_output_tokens = 1024;
    base.permissions.access_mode = crate::config::AccessMode::AutoReview;

    let session = SessionRecord {
        id: crate::session::SessionId::new(),
        project_id: crate::session::ProjectId::new(),
        title: "Session".to_string(),
        status: SessionStatus::Completed,
        cwd: Utf8PathBuf::from("C:/workspace"),
        model: "session-model".to_string(),
        base_url: "http://session:1234".to_string(),
        access_mode: crate::config::AccessMode::FullAccess,
        provider_connection: None,
        model_parameters: crate::session::SessionModelParameters {
            temperature: Some(0.2),
            top_p: Some(0.8),
            top_k: Some(40),
            context_window: None,
            max_output_tokens: Some(2048),
        },
        formal_verification: false,
        session_settings_revision: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
        completed_at_ms: Some(1),
    };
    let override_config = PartialResolvedConfig {
        model: Some(crate::config::model::PartialModelConfig {
            model: Some("override-model".to_string()),
            base_url: Some("http://override:1234".to_string()),
            temperature: Some(0.7),
            max_output_tokens: Some(4096),
            ..crate::config::model::PartialModelConfig::default()
        }),
        permissions: Some(crate::config::model::PartialPermissionsConfig {
            access_mode: Some(crate::config::AccessMode::AutoReview),
            ..crate::config::model::PartialPermissionsConfig::default()
        }),
        ..PartialResolvedConfig::default()
    };

    let effective =
        compose_run_effective_config(base, Some(&session), Some(override_config), "", "");
    effective.model.model == "override-model"
        && effective.model.base_url == "http://override:1234"
        && effective.model.temperature.is_none()
        && effective.model.max_output_tokens == crate::config::DEFAULT_MODEL_MAX_OUTPUT_TOKENS
        && effective.permissions.access_mode == crate::config::AccessMode::AutoReview
}

#[cfg(test)]
fn app_session_settings_remain_when_request_override_is_empty_fixture_passes() -> bool {
    let mut base = ResolvedConfig::default();
    base.model.model = "base-model".to_string();
    base.model.base_url = "http://base:1234".to_string();

    let session = SessionRecord {
        id: crate::session::SessionId::new(),
        project_id: crate::session::ProjectId::new(),
        title: "Session".to_string(),
        status: SessionStatus::Completed,
        cwd: Utf8PathBuf::from("C:/workspace"),
        model: "session-model".to_string(),
        base_url: "http://session:1234".to_string(),
        access_mode: crate::config::AccessMode::FullAccess,
        provider_connection: None,
        model_parameters: crate::session::SessionModelParameters::default(),
        formal_verification: false,
        session_settings_revision: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
        completed_at_ms: Some(1),
    };

    let effective = compose_run_effective_config(base, Some(&session), None, "", "");
    effective.model.model == "session-model"
        && effective.model.base_url == "http://session:1234"
        && effective.permissions.access_mode == crate::config::AccessMode::FullAccess
}

#[cfg(test)]
fn app_per_run_model_and_base_url_win_over_config_override_fixture_passes() -> bool {
    let override_config = PartialResolvedConfig {
        model: Some(crate::config::model::PartialModelConfig {
            model: Some("override-model".to_string()),
            base_url: Some("http://override:1234".to_string()),
            ..crate::config::model::PartialModelConfig::default()
        }),
        ..PartialResolvedConfig::default()
    };
    let effective = compose_run_effective_config(
        ResolvedConfig::default(),
        None,
        Some(override_config),
        "request-model",
        "http://request:1234",
    );
    effective.model.model == "request-model" && effective.model.base_url == "http://request:1234"
}

fn build_user_turn(
    turn_id: crate::protocol::TurnId,
    prepared: &PreparedRunTurn,
    images: &[ImagePart],
    editor_context: Option<crate::session::EditorContext>,
) -> UserTurn {
    let mut items = Vec::new();
    if !prepared.prompt.is_empty() {
        items.push(UserInputItem::Text {
            text: prepared.prompt.clone(),
        });
    }
    items.extend(
        images
            .iter()
            .cloned()
            .map(|image| UserInputItem::Image { image }),
    );
    UserTurn {
        turn_id,
        items,
        prompt_dispatch: prepared.prompt_dispatch.clone(),
        editor_context,
    }
}

fn build_initial_user_turn(
    turn_id: crate::protocol::TurnId,
    prepared: &PreparedRunTurn,
    images: &[ImagePart],
    editor_context: Option<crate::session::EditorContext>,
) -> Option<UserTurn> {
    (!prepared.prompt.trim().is_empty() || !images.is_empty())
        .then(|| build_user_turn(turn_id, prepared, images, editor_context))
}

fn load_image_attachments(
    cwd: &Utf8Path,
    image_paths: &[Utf8PathBuf],
) -> Result<Vec<ImagePart>, AppRunError> {
    let limits = crate::config::ProviderRequestLimits::product_default();
    if image_paths.len() > limits.max_images {
        return Err(AppRunError::Message(format!(
            "too many image attachments: {} provided, maximum is {}",
            image_paths.len(),
            limits.max_images
        )));
    }
    let mut images = Vec::new();
    let mut total_decoded_bytes = 0_u64;
    let mut total_base64_chars = 0_u64;
    for image_path in image_paths {
        let resolved = if image_path.is_absolute() {
            image_path.clone()
        } else {
            cwd.join(image_path)
        };
        let file = fs::File::open(resolved.as_std_path()).map_err(|error| {
            AppRunError::Message(format!("failed to open image `{resolved}`: {error}"))
        })?;
        let metadata = file.metadata().map_err(|error| {
            AppRunError::Message(format!("failed to stat opened image `{resolved}`: {error}"))
        })?;
        if !metadata.is_file() {
            return Err(AppRunError::Message(format!(
                "image attachment `{resolved}` is not a file"
            )));
        }
        if metadata.len() > limits.max_single_image_decoded_bytes {
            return Err(AppRunError::Message(format!(
                "image attachment `{resolved}` is {} bytes; maximum is {} bytes",
                metadata.len(),
                limits.max_single_image_decoded_bytes
            )));
        }
        let mime_type = image_mime_type(&resolved).ok_or_else(|| {
            AppRunError::Message(format!(
                "unsupported image attachment extension for `{resolved}`; supported: png, jpg, jpeg, webp, gif"
            ))
        })?;
        let mut bytes = Vec::with_capacity(
            usize::try_from(metadata.len().min(limits.max_single_image_decoded_bytes))
                .unwrap_or_default(),
        );
        file.take(limits.max_single_image_decoded_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| {
                AppRunError::Message(format!("failed to read image `{resolved}`: {error}"))
            })?;
        if bytes.len() as u64 > limits.max_single_image_decoded_bytes {
            return Err(AppRunError::Message(format!(
                "image attachment `{resolved}` exceeded the maximum of {} bytes while it was being read",
                limits.max_single_image_decoded_bytes
            )));
        }
        let validated = validate_image_bytes(mime_type, &bytes, limits).map_err(|error| {
            AppRunError::Message(format!("image attachment `{resolved}` is invalid: {error}"))
        })?;
        total_decoded_bytes = total_decoded_bytes
            .checked_add(validated.decoded_bytes)
            .ok_or_else(|| AppRunError::Message("image byte total overflowed".to_string()))?;
        if total_decoded_bytes > limits.max_total_image_decoded_bytes {
            return Err(AppRunError::Message(format!(
                "image attachments total {total_decoded_bytes} decoded bytes; maximum is {} bytes",
                limits.max_total_image_decoded_bytes
            )));
        }
        let data_base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        total_base64_chars = total_base64_chars
            .checked_add(data_base64.len() as u64)
            .ok_or_else(|| AppRunError::Message("image base64 total overflowed".to_string()))?;
        if total_base64_chars > limits.max_total_image_base64_chars {
            return Err(AppRunError::Message(format!(
                "image attachments total {total_base64_chars} base64 characters; maximum is {}",
                limits.max_total_image_base64_chars
            )));
        }
        images.push(ImagePart {
            source_path: Some(resolved),
            mime_type: validated.mime_type.to_string(),
            data_base64,
            byte_len: validated.decoded_bytes,
        });
    }
    Ok(images)
}

fn image_mime_type(path: &Utf8Path) -> Option<&'static str> {
    match path.extension().map(|value| value.to_ascii_lowercase()) {
        Some(value) if value == "png" => Some("image/png"),
        Some(value) if value == "jpg" || value == "jpeg" => Some("image/jpeg"),
        Some(value) if value == "webp" => Some("image/webp"),
        Some(value) if value == "gif" => Some("image/gif"),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct PreparedRunTurn {
    prompt: String,
    prompt_dispatch: Option<PromptDispatchPart>,
}

fn prepare_run_turn(
    workspace: &crate::workspace::Workspace,
    request: &RunRequest,
) -> Result<PreparedRunTurn, AppRunError> {
    let mut prompt = request.prompt.clone();
    let mut prompt_dispatch = request
        .prompt_dispatch
        .clone()
        .unwrap_or_else(|| PromptDispatchPart::raw(&request.prompt));

    if let Some(review_request) = &request.review_request {
        let review_scope = match review_request {
            ReviewRequest::Uncommitted => uncommitted_review_scope(workspace),
            ReviewRequest::Branch { base_ref } => branch_review_scope(workspace, base_ref),
        }
        .map_err(|error| AppRunError::Message(error.to_string()))?;
        prompt = build_review_prompt(request.prompt.trim(), &review_scope);
        prompt_dispatch = prompt_dispatch.with_transform(
            &prompt,
            DispatchTransformKind::ReviewEntrypoint,
            Some(review_scope.label()),
        );
    } else if let Some(expanded) = maybe_expand_workflow_command(workspace, &prompt)? {
        prompt = expanded.prompt;
        prompt_dispatch = prompt_dispatch.with_transform(
            &prompt,
            DispatchTransformKind::WorkflowCommand,
            Some(format!("/{}", expanded.name)),
        );
    }

    Ok(PreparedRunTurn {
        prompt,
        prompt_dispatch: Some(prompt_dispatch),
    })
}

fn ensure_new_run_operation_kind(
    expected_active_turn: ActiveTurnExpectation,
) -> Result<(), AppRunError> {
    if let ActiveTurnExpectation::Turn { turn_id, .. } = expected_active_turn {
        return Err(AppRunError::Message(format!(
            "run request captured active turn {turn_id}; use the exact session-steer command",
        )));
    }
    Ok(())
}

fn ensure_run_admission_contract(
    request: &RunRequest,
    preclaimed_root_execution: Option<&AgentRuntimeExecution>,
) -> Result<(), AppRunError> {
    ensure_new_run_operation_kind(request.expected_active_turn)?;
    let supplied_context = request.agent_context.as_ref();
    let preclaimed_context = preclaimed_root_execution.map(|execution| &execution.context);
    if !matches!(
        request.admission_kind,
        RunAdmissionKind::NewUserRun | RunAdmissionKind::RemoteTask { .. }
    ) && (!request.prompt.is_empty()
        || request.continue_last
        || request.title.is_some()
        || request.prompt_dispatch.is_some()
        || request.editor_context.is_some()
        || request.review_request.is_some()
        || !request.image_paths.is_empty()
        || request.session_access_mode_adoption.is_some())
    {
        return Err(AppRunError::Message(
            "an internal run admission cannot carry a direct user mutation payload".to_string(),
        ));
    }
    match request.admission_kind {
        RunAdmissionKind::RemoteTask { .. } => {
            if supplied_context.is_some()
                || preclaimed_context.is_some()
                || request.session_id.is_none()
                || request.prompt.trim().is_empty()
                || request.continue_last
                || request.title.is_some()
                || request.prompt_dispatch.is_some()
                || request.editor_context.is_some()
                || request.review_request.is_some()
                || !request.image_paths.is_empty()
                || request.session_access_mode_adoption.is_some()
                || request.expected_active_turn
                    != (ActiveTurnExpectation::Idle {
                        latest_turn_id: None,
                        revision: 0,
                    })
            {
                return Err(AppRunError::Message(
                    "remote task requires its dedicated initial root admission".into(),
                ));
            }
        }
        RunAdmissionKind::NewUserRun => {
            if supplied_context.is_some() || preclaimed_context.is_some() {
                return Err(AppRunError::Message(
                    "a new user run cannot borrow an agent execution owner".to_string(),
                ));
            }
        }
        RunAdmissionKind::RootContinuation {
            predecessor_turn_id,
            predecessor_revision,
        } => {
            if supplied_context.is_some()
                || preclaimed_context.is_none_or(|context| context.is_sub_agent())
                || request.session_id != preclaimed_context.map(|context| context.session_id())
                || request.expected_active_turn
                    != (ActiveTurnExpectation::Idle {
                        latest_turn_id: Some(predecessor_turn_id),
                        revision: predecessor_revision,
                    })
            {
                return Err(AppRunError::Message(
                    "a root continuation requires its preclaimed root owner and exact completed predecessor"
                        .to_string(),
                ));
            }
        }
        RunAdmissionKind::AgentTrigger { history_item_id } => {
            let exact_context = supplied_context.is_some_and(|context| {
                context.is_sub_agent()
                    && context.trigger_history_item_id() == Some(history_item_id)
                    && context.owner_resume_request_id().is_none()
                    && request.session_id == Some(context.session_id())
            });
            if !exact_context || preclaimed_context.is_some() {
                return Err(AppRunError::Message(
                    "an agent-triggered run requires its exact supplied wake identity".to_string(),
                ));
            }
        }
        RunAdmissionKind::OwnerResume { request_id } => {
            let exact_context = supplied_context.is_some_and(|context| {
                context.is_sub_agent()
                    && context.owner_resume_request_id() == Some(request_id)
                    && context.trigger_history_item_id().is_none()
                    && request.session_id == Some(context.session_id())
            });
            if !exact_context || preclaimed_context.is_some() {
                return Err(AppRunError::Message(
                    "an owner-resume run requires its exact supplied wake identity".to_string(),
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GoalSlashCommand {
    Get,
    Clear,
    SetStatus(ThreadGoalStatus),
    SetObjective(String),
}

fn parse_goal_slash_command(prompt: &str) -> Result<Option<GoalSlashCommand>, AppRunError> {
    let trimmed = prompt.trim();
    let Some(rest) = trimmed.strip_prefix("/goal") else {
        return Ok(None);
    };
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return Ok(None);
    }

    let arg = rest.trim();
    if arg.is_empty() {
        return Ok(Some(GoalSlashCommand::Get));
    }

    match arg.to_ascii_lowercase().as_str() {
        "clear" => Ok(Some(GoalSlashCommand::Clear)),
        "pause" => Ok(Some(GoalSlashCommand::SetStatus(ThreadGoalStatus::Paused))),
        "resume" => Ok(Some(GoalSlashCommand::SetStatus(ThreadGoalStatus::Active))),
        "edit" => Err(AppRunError::Message(
            "Usage: /goal [<objective>|clear|pause|resume]. /goal edit is not available in this surface; send /goal <new objective> to replace the goal."
                .to_string(),
        )),
        _ => {
            validate_thread_goal_objective(arg).map_err(AppRunError::Message)?;
            Ok(Some(GoalSlashCommand::SetObjective(arg.to_string())))
        }
    }
}

fn allows_goal_idle_continuation_after_run(prompt: &str) -> Result<bool, AppRunError> {
    Ok(match parse_goal_slash_command(prompt)? {
        Some(GoalSlashCommand::Get)
        | Some(GoalSlashCommand::Clear)
        | Some(GoalSlashCommand::SetStatus(ThreadGoalStatus::Paused)) => false,
        Some(GoalSlashCommand::SetStatus(ThreadGoalStatus::Active))
        | Some(GoalSlashCommand::SetObjective(_))
        | None => true,
        Some(GoalSlashCommand::SetStatus(_)) => false,
    })
}

#[derive(Debug, Clone)]
struct WorkflowExpansion {
    name: String,
    prompt: String,
}

fn maybe_expand_workflow_command(
    workspace: &crate::workspace::Workspace,
    prompt: &str,
) -> Result<Option<WorkflowExpansion>, AppRunError> {
    let Some((name, args)) = parse_workflow_invocation(prompt) else {
        return Ok(None);
    };
    let path = workspace
        .root
        .join(".moyai/commands")
        .join(format!("{name}.md"));
    let guarded = PathGuard::trusted_internal_path(&path, &workspace.root).map_err(|error| {
        AppRunError::Message(format!("failed to resolve workflow `{path}`: {error}"))
    })?;
    let file = match PathGuard::open_validated_read_file(&guarded) {
        Ok(file) => file,
        Err(crate::error::WorkspaceError::Io(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(AppRunError::Message(format!(
                "failed to open workflow `{path}`: {error}"
            )));
        }
    };
    if !file
        .metadata()
        .map_err(|error| {
            AppRunError::Message(format!("failed to inspect workflow `{path}`: {error}"))
        })?
        .is_file()
    {
        return Err(AppRunError::Message(format!(
            "workflow `{path}` is not a regular file"
        )));
    }
    let mut bytes = Vec::with_capacity(MAX_WORKFLOW_COMMAND_BYTES.saturating_add(1));
    file.take(MAX_WORKFLOW_COMMAND_BYTES.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            AppRunError::Message(format!("failed to read workflow `{path}`: {error}"))
        })?;
    if bytes.len() > MAX_WORKFLOW_COMMAND_BYTES {
        return Err(AppRunError::Message(format!(
            "workflow `{path}` exceeds the source byte limit {MAX_WORKFLOW_COMMAND_BYTES}"
        )));
    }
    let template = String::from_utf8(bytes).map_err(|error| {
        AppRunError::Message(format!("workflow `{path}` is not valid UTF-8: {error}"))
    })?;
    let expanded_body = expand_workflow_template(&template, args)?;
    let relative = path
        .strip_prefix(workspace.root.as_path())
        .map(|value| value.as_str().replace('\\', "/"))
        .unwrap_or_else(|_| path.as_str().replace('\\', "/"));
    Ok(Some(WorkflowExpansion {
        name: name.to_string(),
        prompt: format!(
            "Reusable workflow command: /{name}\nSource: {relative}\n\nWorkflow instructions:\n{expanded_body}"
        ),
    }))
}

fn expand_workflow_template(template: &str, args: Option<&str>) -> Result<String, AppRunError> {
    let expanded_len = if template.contains(WORKFLOW_ARGUMENT_PLACEHOLDER) {
        let placeholder_count = template
            .match_indices(WORKFLOW_ARGUMENT_PLACEHOLDER)
            .count();
        let removed_bytes = placeholder_count
            .checked_mul(WORKFLOW_ARGUMENT_PLACEHOLDER.len())
            .ok_or_else(workflow_expansion_overflow)?;
        let retained_bytes = template
            .len()
            .checked_sub(removed_bytes)
            .ok_or_else(workflow_expansion_overflow)?;
        let argument_bytes = placeholder_count
            .checked_mul(args.unwrap_or("").len())
            .ok_or_else(workflow_expansion_overflow)?;
        retained_bytes
            .checked_add(argument_bytes)
            .ok_or_else(workflow_expansion_overflow)?
    } else if let Some(args) = args.filter(|value| !value.is_empty()) {
        template
            .len()
            .checked_add("\n\nUser arguments:\n".len())
            .and_then(|size| size.checked_add(args.len()))
            .ok_or_else(workflow_expansion_overflow)?
    } else {
        template.len()
    };
    if expanded_len > MAX_EXPANDED_WORKFLOW_BYTES {
        return Err(AppRunError::Message(format!(
            "expanded workflow exceeds the byte limit {MAX_EXPANDED_WORKFLOW_BYTES}"
        )));
    }

    Ok(if template.contains(WORKFLOW_ARGUMENT_PLACEHOLDER) {
        template.replace(WORKFLOW_ARGUMENT_PLACEHOLDER, args.unwrap_or(""))
    } else if let Some(args) = args.filter(|value| !value.is_empty()) {
        format!("{template}\n\nUser arguments:\n{args}")
    } else {
        template.to_string()
    })
}

fn workflow_expansion_overflow() -> AppRunError {
    AppRunError::Message("expanded workflow byte length overflowed this platform".to_string())
}

fn parse_workflow_invocation(prompt: &str) -> Option<(&str, Option<&str>)> {
    let trimmed = prompt.trim_start();
    let rest = trimmed.strip_prefix('/')?;
    let name_len = rest
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .count();
    if name_len == 0 {
        return None;
    }
    let name = &rest[..name_len];
    let args = rest[name_len..].trim();
    Some((name, (!args.is_empty()).then_some(args)))
}

const REVIEW_PROMPT_FILE_LIST_LIMIT: usize = 200;

fn review_git_inspection_commands(scope: &crate::workspace::ReviewScope) -> String {
    match scope.mode {
        crate::workspace::ReviewScopeMode::Uncommitted => [
            "- Inventory: `git --literal-pathspecs --no-optional-locks -c core.fsmonitor=false -c submodule.recurse=false status --short --untracked-files=all --ignore-submodules=all -- .`",
            "- Unstaged diff: `git --literal-pathspecs --no-optional-locks -c core.fsmonitor=false -c submodule.recurse=false diff --no-ext-diff --no-textconv --ignore-submodules=all -- .`",
            "- Staged diff: `git --literal-pathspecs --no-optional-locks -c core.fsmonitor=false -c submodule.recurse=false diff --cached --no-ext-diff --no-textconv --ignore-submodules=all -- .`",
        ]
        .join("\n"),
        crate::workspace::ReviewScopeMode::Branch => scope
            .git
            .resolved_diff_range
            .as_deref()
            .map(|range| {
                format!(
                    "- Branch diff: `git --literal-pathspecs --no-optional-locks -c core.fsmonitor=false -c submodule.recurse=false diff --no-ext-diff --no-textconv --ignore-submodules=all {range} -- .`"
                )
            })
            .unwrap_or_else(|| {
                "- The immutable branch range is unavailable; do not replace it with an unscoped Git command."
                    .to_string()
            }),
    }
}

fn build_review_prompt(raw_prompt: &str, scope: &crate::workspace::ReviewScope) -> String {
    let mode_line = match scope.mode {
        crate::workspace::ReviewScopeMode::Uncommitted => {
            "Review the current uncommitted workspace changes.".to_string()
        }
        crate::workspace::ReviewScopeMode::Branch => format!(
            "Review the current branch diff against {}.",
            scope
                .base_ref
                .as_deref()
                .unwrap_or("the requested base ref")
        ),
    };
    let scope_files = if scope.changed_files.is_empty() {
        "- no changed files were detected by git".to_string()
    } else {
        let listed = scope
            .changed_files
            .iter()
            .take(REVIEW_PROMPT_FILE_LIST_LIMIT)
            .map(|path| format!("- {}", path))
            .collect::<Vec<_>>()
            .join("\n");
        let omitted = scope
            .changed_files
            .len()
            .saturating_sub(REVIEW_PROMPT_FILE_LIST_LIMIT);
        if omitted == 0 {
            listed
        } else {
            format!(
                "{listed}\n- … {omitted} additional changed file(s) are not embedded here; enumerate them only with the authority-scoped Git commands below"
            )
        }
    };
    let git_commands = review_git_inspection_commands(scope);
    let extra_focus = if raw_prompt.is_empty() {
        String::new()
    } else {
        format!("\nAdditional review request:\n{raw_prompt}\n")
    };
    format!(
        "{mode_line}\nBase ref: {}\nHead ref: {}\nGit summary: {}\nChanged files:\n{scope_files}\n\nAuthority-scoped Git inspection:\n- Keep the shell workdir at the selected workspace directory.\n- The trailing `-- .` is the mandatory literal pathspec; do not omit it or replace it with a repository-wide Git command.\n{git_commands}{extra_focus}\nInspect only this scope, gather evidence, and report findings first with severity, path, rationale, and impact. If no material issue is found, say so explicitly.",
        scope.base_ref.as_deref().unwrap_or("HEAD"),
        scope.head_ref.as_deref().unwrap_or("HEAD"),
        scope.summary,
    )
}

struct RendererSink<'a> {
    renderer: &'a mut dyn EventRenderer,
    show_reasoning_summary: bool,
}

impl<'a> RunEventSink for RendererSink<'a> {
    fn emit(&mut self, event: crate::session::RunEvent) -> Result<(), RuntimeError> {
        if matches!(
            event,
            crate::session::RunEvent::ReasoningSummaryDelta { .. }
        ) && !self.show_reasoning_summary
        {
            return Ok(());
        }
        self.renderer
            .render(&event)
            .map_err(|error| RuntimeError::Message(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    mod shared_artifact_tests;
    mod shared_tests;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use base64::Engine as _;
    use camino::Utf8PathBuf;

    use crate::config::{ProviderProfile, ResolvedConfig, ResolvedTurnConfig};
    use crate::protocol::{ModeKind, ProtocolEventStore};
    use crate::session::{
        AdmissionId, NewSession, ProjectId, ProjectRepository, SessionProviderConnection,
        SessionRepository, ThreadGoalStatus,
    };
    use crate::storage::{SqliteStore, StoragePaths, StoreBundle};

    #[cfg(unix)]
    fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(windows)]
    fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }

    #[cfg(unix)]
    fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(windows)]
    fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_dir(target, link)
    }

    #[test]
    fn only_access_mode_updates_use_the_live_root_session_path() {
        let access_only = super::SessionSettingsUpdateRequest {
            session_id: crate::session::SessionId::new(),
            cwd: None,
            model: None,
            base_url: None,
            provider_connection: None,
            access_mode: Some(crate::config::AccessMode::AutoReview),
            reset_model_parameters: false,
            temperature: None,
            top_p: None,
            top_k: None,
            max_output_tokens: None,
        };
        assert!(super::session_settings_request_is_access_only(&access_only));

        let combined = super::SessionSettingsUpdateRequest {
            model: Some("replacement-model".to_string()),
            ..access_only.clone()
        };
        assert!(!super::session_settings_request_is_access_only(&combined));

        let provider_update = super::SessionSettingsUpdateRequest {
            base_url: Some("https://provider.example/v1".to_string()),
            provider_connection: Some(SessionProviderConnection {
                profile: ProviderProfile::OpenAiCompatible,
                api_key_env: Some("PROVIDER_KEY".to_string()),
                extra_headers: Default::default(),
            }),
            ..access_only.clone()
        };
        assert!(!super::session_settings_request_is_access_only(
            &provider_update
        ));

        let no_access = super::SessionSettingsUpdateRequest {
            access_mode: None,
            model: Some("replacement-model".to_string()),
            ..access_only
        };
        assert!(!super::session_settings_request_is_access_only(&no_access));
    }

    #[test]
    fn image_attachment_records_bytes_read_from_the_open_handle() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8");
        let path = root.join("sample.png");
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(640_u32.to_be_bytes());
        bytes.extend(480_u32.to_be_bytes());
        std::fs::write(&path, &bytes).expect("image fixture");

        let images = super::load_image_attachments(&root, &[path]).expect("attachment");

        assert_eq!(images.len(), 1);
        assert_eq!(images[0].byte_len, bytes.len() as u64);
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&images[0].data_base64)
                .expect("base64"),
            bytes
        );
    }

    #[tokio::test]
    async fn retained_edit_images_are_exact_and_scoped_to_the_initial_draft_turn() {
        let config = ResolvedConfig::default();
        let (service, _store, workspace, _runtime) = run_service_fixture(config.clone()).await;
        let path = workspace.cwd.join("original.png");
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(1_u32.to_be_bytes());
        bytes.extend(1_u32.to_be_bytes());
        std::fs::write(&path, &bytes).unwrap();
        let snapshots = super::load_image_attachments(&workspace.cwd, &[path.clone()]).unwrap();
        std::fs::remove_file(&path).unwrap();
        let session_id = crate::session::SessionId::new();
        let edited = service.with_retained_edit_images(session_id, snapshots.clone());
        let mut request = control_run_request(config, &workspace, session_id, "edited text");
        let loaded = edited.run_image_attachments(&request).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].data_base64, snapshots[0].data_base64);
        assert!(service.run_image_attachments(&request).unwrap().is_empty());
        request.session_id = Some(crate::session::SessionId::new());
        assert!(edited.run_image_attachments(&request).is_err());
        request.session_id = Some(session_id);
        request.admission_kind = crate::app::RunAdmissionKind::RootContinuation {
            predecessor_turn_id: crate::protocol::TurnId::new(),
            predecessor_revision: 1,
        };
        assert!(edited.run_image_attachments(&request).unwrap().is_empty());
        let mut corrupt = snapshots;
        corrupt[0].data_base64 = "invalid image".into();
        request.admission_kind = crate::app::RunAdmissionKind::NewUserRun;
        assert!(
            service
                .with_retained_edit_images(session_id, corrupt)
                .run_image_attachments(&request)
                .unwrap_err()
                .to_string()
                .contains("保存済みの画像を読み込めません")
        );
    }

    #[test]
    fn image_only_turn_is_retained_as_initial_user_input() {
        let turn_id = crate::protocol::TurnId::new();
        let prepared = super::PreparedRunTurn {
            prompt: String::new(),
            prompt_dispatch: Some(crate::session::PromptDispatchPart::raw("")),
        };
        let image = crate::session::ImagePart {
            source_path: None,
            mime_type: "image/png".to_string(),
            data_base64: "iVBORw0KGgo=".to_string(),
            byte_len: 8,
        };

        let turn = super::build_initial_user_turn(turn_id, &prepared, &[image], None)
            .expect("image-only input");

        assert_eq!(turn.turn_id, turn_id);
        assert!(matches!(
            turn.items.as_slice(),
            [crate::protocol::UserInputItem::Image { .. }]
        ));
    }

    #[test]
    fn nested_workspace_expands_a_project_root_workflow_without_widening_tool_authority() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project_root =
            Utf8PathBuf::from_path_buf(temp.path().join("aaa")).expect("utf8 project root");
        let selected = project_root.join("bbb");
        std::fs::create_dir_all(project_root.join(".git")).expect("git marker");
        std::fs::create_dir_all(project_root.join(".moyai/commands"))
            .expect("project commands directory");
        std::fs::create_dir_all(&selected).expect("selected directory");
        std::fs::write(
            project_root.join(".moyai/commands/inspect.md"),
            "Inspect {{args}} inside the selected workspace.",
        )
        .expect("workflow fixture");
        let ordinary_project_file = project_root.join("outside-selected.txt");
        std::fs::write(&ordinary_project_file, "not workflow authority")
            .expect("ordinary project fixture");
        let workspace =
            crate::workspace::WorkspaceDiscovery::discover(&selected, &ResolvedConfig::default())
                .expect("nested workspace");

        let expanded = super::maybe_expand_workflow_command(&workspace, "/inspect carefully")
            .expect("workflow expansion")
            .expect("project workflow");

        assert_eq!(workspace.root, project_root);
        assert_eq!(workspace.authority_root(), selected);
        assert!(
            expanded
                .prompt
                .contains("Source: .moyai/commands/inspect.md")
        );
        assert!(
            expanded
                .prompt
                .contains("Inspect carefully inside the selected workspace.")
        );
        assert!(
            crate::workspace::PathGuard::require_path(
                &workspace,
                &ordinary_project_file,
                crate::workspace::AccessKind::Read,
            )
            .is_err(),
            "loading one project workflow must not widen ordinary typed reads to the project root"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn workflow_command_link_cannot_ingest_an_external_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 root");
        let external =
            Utf8PathBuf::from_path_buf(temp.path().join("external.md")).expect("utf8 external");
        std::fs::create_dir_all(root.join(".moyai/commands")).expect("commands directory");
        std::fs::write(&external, "EXTERNAL_WORKFLOW_SECRET").expect("external fixture");
        symlink_file(
            external.as_std_path(),
            root.join(".moyai/commands/escape.md").as_std_path(),
        )
        .expect("workflow symlink fixture");
        let workspace = crate::workspace::WorkspaceDiscovery::discover_fixed_root(
            &root,
            &ResolvedConfig::default(),
        )
        .expect("workspace");

        let error = super::maybe_expand_workflow_command(&workspace, "/escape")
            .expect_err("external workflow link must fail closed");

        assert!(error.to_string().contains("outside"));
        assert!(!error.to_string().contains("EXTERNAL_WORKFLOW_SECRET"));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn workflow_command_directory_link_cannot_escape_the_workspace() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 root");
        let external_commands = Utf8PathBuf::from_path_buf(temp.path().join("external-commands"))
            .expect("utf8 external commands");
        std::fs::create_dir_all(root.join(".moyai")).expect("moyai directory");
        std::fs::create_dir_all(&external_commands).expect("external commands directory");
        std::fs::write(
            external_commands.join("escape.md"),
            "EXTERNAL_DIRECTORY_WORKFLOW_SECRET",
        )
        .expect("external workflow fixture");
        symlink_dir(
            external_commands.as_std_path(),
            root.join(".moyai/commands").as_std_path(),
        )
        .expect("workflow directory symlink fixture");
        let workspace = crate::workspace::WorkspaceDiscovery::discover_fixed_root(
            &root,
            &ResolvedConfig::default(),
        )
        .expect("workspace");

        let error = super::maybe_expand_workflow_command(&workspace, "/escape")
            .expect_err("external workflow directory link must fail closed");

        assert!(error.to_string().contains("outside"));
        assert!(
            !error
                .to_string()
                .contains("EXTERNAL_DIRECTORY_WORKFLOW_SECRET")
        );
    }

    #[test]
    fn workflow_command_rejects_a_template_above_the_byte_cap() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 root");
        std::fs::create_dir_all(root.join(".moyai/commands")).expect("commands directory");
        std::fs::write(
            root.join(".moyai/commands/large.md"),
            vec![b'x'; super::MAX_WORKFLOW_COMMAND_BYTES + 1],
        )
        .expect("large workflow fixture");
        let workspace = crate::workspace::WorkspaceDiscovery::discover_fixed_root(
            &root,
            &ResolvedConfig::default(),
        )
        .expect("workspace");

        let error = super::maybe_expand_workflow_command(&workspace, "/large")
            .expect_err("oversized workflow must fail closed");

        assert!(error.to_string().contains("byte limit"));
        assert!(error.to_string().contains("16384"));

        std::fs::write(
            root.join(".moyai/commands/exact.md"),
            vec![b'y'; super::MAX_WORKFLOW_COMMAND_BYTES],
        )
        .expect("exact-limit workflow fixture");
        let exact = super::maybe_expand_workflow_command(&workspace, "/exact")
            .expect("exact-limit workflow")
            .expect("workflow expansion");
        assert!(
            exact
                .prompt
                .ends_with(&"y".repeat(super::MAX_WORKFLOW_COMMAND_BYTES))
        );
    }

    #[test]
    fn workflow_command_rejects_argument_amplification_before_replacement() {
        let template = super::WORKFLOW_ARGUMENT_PLACEHOLDER.repeat(9);
        let args = "z".repeat(8 * 1024);

        let error = super::expand_workflow_template(&template, Some(&args))
            .expect_err("amplified workflow must fail before replacement");

        assert!(error.to_string().contains("byte limit 65536"));
    }

    #[test]
    fn workflow_command_preserves_small_argument_expansion_contracts() {
        assert_eq!(
            super::expand_workflow_template("Do {{args}} now.", Some("the task"))
                .expect("placeholder expansion"),
            "Do the task now."
        );
        assert_eq!(
            super::expand_workflow_template("Do the task.", Some("carefully"))
                .expect("argument append"),
            "Do the task.\n\nUser arguments:\ncarefully"
        );
    }

    #[test]
    fn workflow_invocation_parser_borrows_large_arguments_from_the_request() {
        let prompt = format!(
            "/review {}",
            "x".repeat(super::MAX_EXPANDED_WORKFLOW_BYTES + 1)
        );

        let (name, args) = super::parse_workflow_invocation(&prompt).expect("workflow invocation");
        let args = args.expect("workflow arguments");
        let prompt_start = prompt.as_ptr() as usize;
        let prompt_end = prompt_start + prompt.len();

        for pointer in [name.as_ptr() as usize, args.as_ptr() as usize] {
            assert!(
                (prompt_start..prompt_end).contains(&pointer),
                "parser must not allocate an owned copy before workflow limits are checked"
            );
        }
    }

    #[test]
    fn image_attachment_rejects_a_sparse_file_above_the_hard_cap() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8");
        let path = root.join("oversized.png");
        let file = std::fs::File::create(&path).expect("image fixture");
        file.set_len(
            crate::config::ProviderRequestLimits::product_default().max_single_image_decoded_bytes
                + 1,
        )
        .expect("sparse length");

        let error = super::load_image_attachments(&root, &[path])
            .expect_err("oversized image must be rejected");

        assert!(error.to_string().contains("maximum"));
    }

    #[test]
    fn image_attachment_rejects_extension_and_magic_mismatch() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8");
        let path = root.join("mismatch.jpg");
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(1_u32.to_be_bytes());
        bytes.extend(1_u32.to_be_bytes());
        std::fs::write(&path, bytes).expect("image fixture");

        let error = super::load_image_attachments(&root, &[path])
            .expect_err("MIME mismatch must be rejected");

        assert!(error.to_string().contains("declared MIME"));
    }

    #[test]
    fn complete_run_config_preserves_explicit_absence_without_relayering() {
        let mut base = ResolvedConfig::default();
        base.model.api_key_env = Some("STALE_API_KEY".to_string());
        base.model.temperature = Some(0.9);
        base.model.extra_body_json = Some(serde_json::json!({ "stale": true }));

        let mut resolved = ResolvedConfig::default();
        resolved.model.model = "resolved-model".to_string();
        resolved.model.api_key_env = None;
        resolved.model.temperature = None;
        resolved.model.extra_body_json = None;

        let materialized = super::materialize_run_config(
            base,
            None,
            &crate::app::RunConfigInput::Resolved(resolved),
        );

        assert_eq!(materialized.model.model, "resolved-model");
        assert_eq!(materialized.model.api_key_env, None);
        assert_eq!(materialized.model.temperature, None);
        assert_eq!(materialized.model.extra_body_json, None);
    }

    #[test]
    fn layered_endpoint_changes_never_forward_unowned_provider_credentials() {
        let mut base = ResolvedConfig::default();
        base.model.base_url = "https://provider-a.example/v1".to_string();
        base.model.provider_profile = ProviderProfile::OpenAiCompatible;
        base.model.api_key_env = Some("PROVIDER_A_KEY".to_string());
        base.model.extra_headers = std::collections::BTreeMap::from([(
            "Authorization".to_string(),
            "Bearer provider-a-secret".to_string(),
        )]);
        base.model.extra_body_json = Some(serde_json::json!({"api_key": "provider-a-body-secret"}));
        let legacy_session = crate::session::SessionRecord {
            id: crate::session::SessionId::new(),
            project_id: crate::session::ProjectId::new(),
            title: "legacy".to_string(),
            status: crate::session::SessionStatus::Idle,
            cwd: Utf8PathBuf::from("C:/workspace"),
            model: "legacy-model".to_string(),
            base_url: "https://provider-b.example/v1".to_string(),
            access_mode: crate::config::AccessMode::AutoReview,
            model_parameters: Default::default(),
            provider_connection: None,
            formal_verification: false,
            session_settings_revision: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
            completed_at_ms: None,
        };

        let legacy =
            super::compose_run_effective_config(base.clone(), Some(&legacy_session), None, "", "");
        assert_eq!(
            legacy.model.provider_profile,
            ProviderProfile::OpenAiCompatible
        );
        assert_eq!(legacy.model.api_key_env, None);
        assert!(legacy.model.extra_headers.is_empty());
        assert_eq!(legacy.model.extra_body_json, None);

        let partial_override = super::compose_run_effective_config(
            base.clone(),
            None,
            Some(crate::config::model::PartialResolvedConfig {
                model: Some(crate::config::model::PartialModelConfig {
                    base_url: Some("https://provider-c.example/v1".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            "",
            "",
        );
        assert_eq!(partial_override.model.api_key_env, None);
        assert!(partial_override.model.extra_headers.is_empty());
        assert_eq!(partial_override.model.extra_body_json, None);

        let atomic_override = super::compose_run_effective_config(
            base.clone(),
            None,
            Some(
                crate::cli::ProviderConnectionOverrideArgs {
                    base_url: Some("https://provider-c.example/v1".to_string()),
                    provider_profile: Some(ProviderProfile::OpenAiResponses),
                    api_key_env: Some("PROVIDER_C_KEY".to_string()),
                }
                .config_patch()
                .expect("atomic provider patch"),
            ),
            "",
            "",
        );
        assert_eq!(
            atomic_override.model.provider_profile,
            ProviderProfile::OpenAiResponses
        );
        assert_eq!(
            atomic_override.model.api_key_env.as_deref(),
            Some("PROVIDER_C_KEY")
        );
        assert!(atomic_override.model.extra_headers.is_empty());
        assert_eq!(atomic_override.model.extra_body_json, None);

        let request_override = super::compose_run_effective_config(
            base,
            None,
            None,
            "",
            "https://provider-d.example/v1",
        );
        assert_eq!(request_override.model.api_key_env, None);
        assert!(request_override.model.extra_headers.is_empty());
        assert_eq!(request_override.model.extra_body_json, None);
    }

    #[test]
    fn explicit_session_connection_remains_bound_to_its_session_endpoint() {
        let mut base = ResolvedConfig::default();
        base.model.base_url = "https://provider-a.example/v1".to_string();
        base.model.api_key_env = Some("PROVIDER_A_KEY".to_string());
        base.model.extra_body_json = Some(serde_json::json!({"api_key": "provider-a-body-secret"}));
        let session_connection = SessionProviderConnection {
            profile: ProviderProfile::OpenAiResponses,
            api_key_env: Some("PROVIDER_B_KEY".to_string()),
            extra_headers: std::collections::BTreeMap::from([(
                "X-Provider".to_string(),
                "provider-b".to_string(),
            )]),
        };
        let session = crate::session::SessionRecord {
            id: crate::session::SessionId::new(),
            project_id: crate::session::ProjectId::new(),
            title: "bound".to_string(),
            status: crate::session::SessionStatus::Idle,
            cwd: Utf8PathBuf::from("C:/workspace"),
            model: "bound-model".to_string(),
            base_url: "https://provider-b.example/v1".to_string(),
            access_mode: crate::config::AccessMode::AutoReview,
            model_parameters: Default::default(),
            provider_connection: Some(session_connection.clone()),
            formal_verification: false,
            session_settings_revision: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
            completed_at_ms: None,
        };

        let effective = super::compose_run_effective_config(base, Some(&session), None, "", "");
        assert_eq!(effective.model.base_url, session.base_url);
        assert_eq!(effective.model.provider_profile, session_connection.profile);
        assert_eq!(effective.model.api_key_env, session_connection.api_key_env);
        assert_eq!(
            effective.model.extra_headers,
            session_connection.extra_headers
        );
        assert_eq!(effective.model.extra_body_json, None);
    }

    #[test]
    fn review_prompt_bounds_file_inventory_and_requires_scoped_git_commands() {
        let scope = crate::workspace::ReviewScope {
            mode: crate::workspace::ReviewScopeMode::Uncommitted,
            base_ref: Some("HEAD".to_string()),
            head_ref: Some("feature/review".to_string()),
            changed_files: (0..=super::REVIEW_PROMPT_FILE_LIST_LIMIT)
                .map(|index| Utf8PathBuf::from(format!("src/file-{index:03}.rs")))
                .collect(),
            summary: "201 files changed".to_string(),
            git: crate::workspace::ReviewGitScope {
                literal_pathspec: Some("nested/workspace".to_string()),
                resolved_diff_range: None,
            },
        };

        let prompt = super::build_review_prompt("", &scope);

        assert!(prompt.contains("src/file-000.rs"));
        assert!(prompt.contains("src/file-199.rs"));
        assert!(!prompt.contains("src/file-200.rs"));
        assert!(prompt.contains("1 additional changed file(s) are not embedded"));
        assert!(prompt.contains("--no-optional-locks"));
        assert!(prompt.contains("-c core.fsmonitor=false"));
        assert!(prompt.contains("status --short"));
        assert!(prompt.contains("diff --no-ext-diff"));
        assert!(prompt.contains("mandatory literal pathspec"));
        assert!(prompt.contains("-- ."));
        assert!(!prompt.contains("enumerate the authoritative scope with git"));
    }

    #[test]
    fn branch_review_prompt_uses_the_resolved_range_and_mandatory_scope_pathspec() {
        let resolved_range =
            "0123456789abcdef0123456789abcdef01234567...89abcdef0123456789abcdef0123456789abcdef";
        let scope = crate::workspace::ReviewScope {
            mode: crate::workspace::ReviewScopeMode::Branch,
            base_ref: Some("feature/base".to_string()),
            head_ref: Some("feature/review".to_string()),
            changed_files: vec![Utf8PathBuf::from("src/lib.rs")],
            summary: "1 file changed".to_string(),
            git: crate::workspace::ReviewGitScope {
                literal_pathspec: Some("nested/workspace".to_string()),
                resolved_diff_range: Some(resolved_range.to_string()),
            },
        };

        let prompt = super::build_review_prompt("", &scope);

        assert!(prompt.contains(resolved_range));
        assert!(prompt.contains("-- ."));
        assert!(prompt.contains("do not omit it"));
    }

    struct UnreachableLlm;

    #[async_trait::async_trait(?Send)]
    impl crate::llm::LlmClient for UnreachableLlm {
        async fn stream_chat(
            &self,
            _request: crate::llm::ChatRequest,
            _cancel: tokio_util::sync::CancellationToken,
            _sink: &mut dyn crate::llm::LlmEventSink,
        ) -> Result<crate::llm::LlmResponseSummary, crate::error::LlmError> {
            panic!("turn policy failure must happen before model dispatch")
        }
    }

    struct NoPrompt;

    impl crate::cli::ConfirmationPrompt for NoPrompt {
        fn confirm(
            &mut self,
            _request: &crate::tool::PermissionRequest,
        ) -> Result<crate::cli::ReviewDecision, crate::error::CliPromptError> {
            Ok(crate::cli::ReviewDecision::Denied)
        }
    }

    async fn run_service_fixture(
        config: ResolvedConfig,
    ) -> (
        Arc<super::RunService>,
        StoreBundle,
        crate::workspace::Workspace,
        Arc<crate::app::AgentRuntime>,
    ) {
        run_service_fixture_with_llm(config, Arc::new(UnreachableLlm)).await
    }

    async fn run_service_fixture_with_llm(
        config: ResolvedConfig,
        llm: Arc<dyn crate::llm::LlmClient>,
    ) -> (
        Arc<super::RunService>,
        StoreBundle,
        crate::workspace::Workspace,
        Arc<crate::app::AgentRuntime>,
    ) {
        run_service_fixture_with_llm_and_shells(config, llm, Default::default()).await
    }

    async fn run_service_fixture_with_llm_and_shells(
        config: ResolvedConfig,
        llm: Arc<dyn crate::llm::LlmClient>,
        managed_shells: crate::tool::shell::ManagedShells,
    ) -> (
        Arc<super::RunService>,
        StoreBundle,
        crate::workspace::Workspace,
        Arc<crate::app::AgentRuntime>,
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = Utf8PathBuf::from_path_buf(temp.keep().join("data")).expect("utf8 data dir");
        std::fs::create_dir_all(data_dir.as_std_path()).expect("data dir");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir: data_dir.clone(),
        };
        let sqlite = SqliteStore::open(&paths).expect("store");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let workspace =
            crate::workspace::WorkspaceDiscovery::discover_fixed_root(&data_dir, &config)
                .expect("workspace");
        store
            .project_repo()
            .upsert_project(workspace.project_id, &workspace.root, "test", "none")
            .await
            .expect("project");
        let session_service = crate::session::SessionService::new(store.clone());
        let agent_runtime = Arc::new(crate::app::AgentRuntime::new(
            store.clone(),
            session_service.clone(),
        ));
        let tool_services = crate::tool::context::ToolServices {
            edit_safety: crate::edit::EditSafety::default(),
            formatter: crate::edit::Formatter::new(config.format.clone()),
            change_tracker: crate::edit::ChangeTracker::default(),
            store: store.clone(),
            storage_paths: store.paths().clone(),
            truncator: crate::tool::truncate::ToolTruncator,
            mcp: Arc::new(crate::mcp::McpClient::new(config.mcp.clone())),
            skills: crate::skill::SkillsService::new(),
            managed_shells,
        };
        let agent_loop = crate::agent::AgentLoop::new(
            llm,
            crate::tool::registry::ToolRegistry::core_agent_for_config(&config),
            store.clone(),
            crate::agent::PromptBuilder,
            tool_services,
        );
        let run_service = Arc::new(super::RunService::new(
            store.clone(),
            config,
            workspace.clone(),
            session_service,
            agent_loop,
            crate::runtime::SessionRuntimeEventHub::new(16),
            agent_runtime.clone(),
        ));
        agent_runtime
            .bind_run_service(Arc::downgrade(&run_service))
            .expect("bind run service");
        (run_service, store, workspace, agent_runtime)
    }

    async fn retained_child_fixture(
        run_service: &super::RunService,
        store: &StoreBundle,
        workspace: &crate::workspace::Workspace,
        config: &ResolvedConfig,
    ) -> (crate::session::SessionRecord, crate::session::SessionRecord) {
        let start = |title: &str| crate::session::SessionStartRequest {
            selector: crate::session::SessionSelector::New,
            title: Some(title.to_string()),
            cwd: workspace.cwd.clone(),
            model: config.model.model.clone(),
            base_url: config.model.base_url.clone(),
            access_mode: config.permissions.access_mode,
            provider_connection: Some(
                crate::session::SessionProviderConnection::from_model_config(&config.model),
            ),
        };
        let root = run_service
            .session_service
            .start_or_resume(start("root"), workspace.clone())
            .await
            .expect("root session");
        let child = run_service
            .session_service
            .start_or_resume(start("child"), workspace.clone())
            .await
            .expect("child session");
        store
            .session_repo()
            .insert_session_spawn_edge(
                root.session.id,
                root.session.id,
                child.session.id,
                "/root/worker",
                "worker",
            )
            .await
            .expect("retained child edge");
        (root.session, child.session)
    }

    fn control_run_request(
        config: ResolvedConfig,
        workspace: &crate::workspace::Workspace,
        session_id: crate::session::SessionId,
        prompt: &str,
    ) -> crate::app::RunRequest {
        crate::app::RunRequest {
            prompt: prompt.to_string(),
            session_id: Some(session_id),
            continue_last: false,
            title: None,
            cwd: workspace.cwd.clone(),
            config: crate::app::RunConfigInput::Resolved(config),
            output_mode: crate::cli::OutputMode::Human,
            show_reasoning_summary: false,
            prompt_dispatch: None,
            editor_context: None,
            review_request: None,
            image_paths: Vec::new(),
            run_control: crate::runtime::RunControl::new(),
            session_access_mode_adoption: None,
            agent_confirmation: None,
            agent_context: None,
            admission_kind: crate::app::RunAdmissionKind::NewUserRun,
            expected_active_turn: crate::session::ActiveTurnExpectation::initial_idle(),
        }
    }

    async fn heartbeat_active_turn_fixture(
        title: &str,
    ) -> (
        StoreBundle,
        crate::session::SessionId,
        AdmissionId,
        crate::protocol::TurnId,
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = Utf8PathBuf::from_path_buf(temp.keep().join("data")).expect("utf8 data dir");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir: data_dir.clone(),
        };
        let sqlite = SqliteStore::open(&paths).expect("store");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "test", "none")
            .await
            .expect("project");
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id,
                title: title.to_string(),
                cwd: data_dir,
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("session");
        let turn_id = crate::protocol::TurnId::new();
        let admission_id = store
            .session_repo()
            .admit_session_turn(session.id, turn_id)
            .await
            .expect("admission")
            .expect("admitted")
            .admission_id;
        (store, session.id, admission_id, turn_id)
    }

    #[tokio::test]
    async fn root_stop_targets_the_admitted_pending_turn_instead_of_terminal_last_turn() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _agent_runtime) =
            run_service_fixture(config.clone()).await;
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id: workspace.project_id,
                title: "pending root Stop target".to_string(),
                cwd: workspace.cwd.clone(),
                model: config.model.model.clone(),
                base_url: config.model.base_url.clone(),
                access_mode: config.permissions.access_mode,
                provider_connection: Some(SessionProviderConnection::from_model_config(
                    &config.model,
                )),
            })
            .await
            .expect("session");
        let root_scope_control = crate::runtime::RunControl::new();

        let turn_a = crate::protocol::TurnId::new();
        let plan_a = root_scope_control
            .begin_root_admission(session.id, turn_a)
            .expect("publish A plan");
        let admission_a = store
            .session_repo()
            .admit_session_turn(session.id, turn_a)
            .await
            .expect("admit A")
            .expect("A admitted");
        plan_a
            .commit(admission_a.admission_revision)
            .expect("publish A receipt");
        assert_eq!(
            commit_completed_turn(&store, session.id, admission_a.admission_id, turn_a).await,
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        let turn_b = crate::protocol::TurnId::new();
        let plan_b = root_scope_control
            .begin_root_admission(session.id, turn_b)
            .expect("publish pending B plan");
        let stop_plan = match run_service
            .seal_root_execution_for_stop(&root_scope_control)
            .expect("seal root Stop")
        {
            super::RootExecutionStopSealOutcome::Acquired(plan) => plan,
            outcome => panic!("expected acquired Stop plan, got {outcome:?}"),
        };
        let claim_service = Arc::clone(&run_service);
        let claim_control = root_scope_control.clone();
        let claim_task = tokio::spawn(async move {
            claim_service
                .claim_root_execution_stop(&claim_control, stop_plan)
                .await
        });
        let admission_b = match store
            .session_repo()
            .admit_root_continuation_turn_with_initial_user_turn(
                session.id,
                turn_b,
                None,
                turn_a,
                admission_a.admission_revision,
                false,
            )
            .await
            .expect("admit B")
        {
            crate::storage::session_repo::ActiveGoalTurnAdmission::Admitted(snapshot) => snapshot,
            outcome => panic!("expected admitted B, got {outcome:?}"),
        };
        plan_b
            .commit(admission_b.admission_revision)
            .expect("publish B receipt");

        let claim = claim_task
            .await
            .expect("claim task")
            .expect("root Stop claim");
        assert_eq!(
            claim.expected_active_turn,
            Some(crate::session::ActiveTurnExpectation::Turn {
                turn_id: turn_b,
                revision: admission_b.admission_revision,
            })
        );
        assert!(matches!(
            store
                .session_repo()
                .renew_admitted_run_lease(session.id, admission_b.admission_id, turn_b)
                .await
                .expect("B renewal observes request"),
            crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome::InterruptRequested(
                crate::protocol::TurnInterruptionCause::UserStop
            )
        ));
        assert_eq!(
            run_service
                .session_service
                .request_exact_execution_interrupt(
                    session.id,
                    turn_a,
                    admission_a.admission_revision,
                    crate::protocol::TurnInterruptionCause::UserStop,
                )
                .await
                .expect("stale A request"),
            crate::session::ExactExecutionInterruptRequestOutcome::TargetChanged,
            "the settled pending B must be the only durable Stop request target"
        );
    }

    #[tokio::test]
    async fn cross_process_root_stop_waits_for_every_local_commit_reservation() {
        enum HeldReservation {
            Effect(crate::runtime::ToolEffectCommitReservation),
            Settlement(crate::runtime::ToolSettlementReservation),
            Success(crate::runtime::SuccessCommitReservation),
        }

        impl HeldReservation {
            fn release(self) {
                match self {
                    Self::Effect(reservation) => reservation.release(),
                    Self::Settlement(reservation) => reservation.release(),
                    Self::Success(reservation) => reservation.release(),
                }
            }
        }

        for phase in ["effect_committing", "tool_settling", "success_committing"] {
            let temp = tempfile::tempdir().expect("tempdir");
            let data_dir =
                Utf8PathBuf::from_path_buf(temp.keep().join(phase)).expect("utf8 data dir");
            std::fs::create_dir_all(data_dir.as_std_path()).expect("data dir");
            let paths = StoragePaths {
                database_path: data_dir.join("moyai.sqlite3"),
                truncation_dir: data_dir.join("truncation"),
                data_dir: data_dir.clone(),
            };
            let owner_sqlite = SqliteStore::open(&paths).expect("owner store");
            owner_sqlite.migrate().expect("owner migration");
            let requester_sqlite = SqliteStore::open(&paths).expect("requester store");
            requester_sqlite.migrate().expect("requester migration");
            let owner = StoreBundle::new(owner_sqlite);
            let requester = StoreBundle::new(requester_sqlite);
            let project_id = ProjectId::new();
            owner
                .project_repo()
                .upsert_project(project_id, &data_dir, "test", "none")
                .await
                .expect("project");
            let session = owner
                .session_repo()
                .create_session(NewSession {
                    project_id,
                    title: phase.to_string(),
                    cwd: data_dir.clone(),
                    model: "model".to_string(),
                    base_url: "http://localhost:1234".to_string(),
                    access_mode: crate::config::AccessMode::AutoReview,
                    provider_connection: None,
                })
                .await
                .expect("session");
            let turn_a = crate::protocol::TurnId::new();
            let admission_a = owner
                .session_repo()
                .admit_session_turn(session.id, turn_a)
                .await
                .expect("admit A")
                .expect("A admitted");
            let root_scope = crate::runtime::RunControl::new();
            root_scope
                .begin_root_admission(session.id, turn_a)
                .expect("publish root admission")
                .commit(admission_a.admission_revision)
                .expect("publish root receipt");
            let turn_control = crate::runtime::RunControl::new();
            let reservation = match phase {
                "effect_committing" => HeldReservation::Effect(
                    turn_control
                        .begin_tool_effect_commit()
                        .expect("effect commit reservation"),
                ),
                "tool_settling" => HeldReservation::Settlement(
                    turn_control
                        .begin_tool_settlement()
                        .expect("tool settlement reservation"),
                ),
                "success_committing" => HeldReservation::Success(
                    turn_control
                        .begin_success_commit()
                        .expect("success commit reservation"),
                ),
                _ => unreachable!(),
            };
            assert_eq!(
                crate::session::SessionService::new(requester.clone())
                    .request_exact_execution_interrupt(
                        session.id,
                        turn_a,
                        admission_a.admission_revision,
                        crate::protocol::TurnInterruptionCause::UserStop,
                    )
                    .await
                    .unwrap_or_else(|error| panic!("{phase} request: {error}")),
                crate::session::ExactExecutionInterruptRequestOutcome::Recorded
            );
            assert_eq!(
                owner
                    .session_repo()
                    .get_session(session.id)
                    .await
                    .unwrap_or_else(|error| panic!("{phase} running session: {error}"))
                    .status,
                crate::session::SessionStatus::Running
            );
            assert!(
                owner
                    .session_repo()
                    .durable_terminal_for_turn(session.id, turn_a)
                    .await
                    .unwrap_or_else(|error| panic!("{phase} pre-renew terminal: {error}"))
                    .is_none()
            );

            assert!(matches!(
                super::renew_admitted_run_lease_with_terminal_cancel(
                    owner.session_repo(),
                    session.id,
                    admission_a.admission_id,
                    turn_a,
                    Some(root_scope.clone()),
                    turn_control.clone(),
                    None,
                )
                .await
                .unwrap_or_else(|error| panic!("{phase} renewal: {error}")),
                crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome::InterruptRequested(
                    crate::protocol::TurnInterruptionCause::UserStop
                )
            ));
            assert!(root_scope.root_admission_stop_is_sealed());
            assert_eq!(
                turn_control.cause(),
                None,
                "{phase} must defer UserStop behind the exact local reservation"
            );
            assert_eq!(
                owner
                    .session_repo()
                    .get_session(session.id)
                    .await
                    .unwrap_or_else(|error| panic!("{phase} deferred session: {error}"))
                    .status,
                crate::session::SessionStatus::Running
            );
            assert!(
                owner
                    .session_repo()
                    .durable_terminal_for_turn(session.id, turn_a)
                    .await
                    .unwrap_or_else(|error| panic!("{phase} deferred terminal: {error}"))
                    .is_none(),
                "durable terminal must not overtake {phase}"
            );

            reservation.release();
            let user_stop = crate::runtime::RunCancellationCause::Interruption(
                crate::protocol::TurnInterruptionCause::UserStop,
            );
            assert_eq!(turn_control.cause(), Some(user_stop.clone()));
            let terminal_a = super::settle_admitted_run_result(
                &owner,
                session.id,
                admission_a.admission_id,
                turn_a,
                Some(user_stop),
                Err(crate::error::AppRunError::Message(
                    "worker observed durable exact root Stop".to_string(),
                )),
            )
            .await
            .unwrap_or_else(|error| panic!("{phase} terminal settlement: {error}"));
            assert!(matches!(
                terminal_a.terminal().outcome,
                crate::protocol::TurnTerminalOutcome::Interrupted {
                    cause: crate::protocol::TurnInterruptionCause::UserStop
                }
            ));

            let turn_b = crate::protocol::TurnId::new();
            let admission_b = owner
                .session_repo()
                .admit_session_turn(session.id, turn_b)
                .await
                .expect("admit replacement B")
                .expect("B admitted after exact A request was consumed");
            assert!(matches!(
                owner
                    .session_repo()
                    .renew_admitted_run_lease(session.id, admission_b.admission_id, turn_b)
                    .await
                    .unwrap_or_else(|error| panic!("{phase} B renewal: {error}")),
                crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome::Renewed
            ));
            assert_eq!(
                crate::session::SessionService::new(requester.clone())
                    .request_exact_execution_interrupt(
                        session.id,
                        turn_a,
                        admission_a.admission_revision,
                        crate::protocol::TurnInterruptionCause::UserStop,
                    )
                    .await
                    .unwrap_or_else(|error| panic!("{phase} stale A request: {error}")),
                crate::session::ExactExecutionInterruptRequestOutcome::TargetChanged,
                "a stale A request must not classify replacement B during {phase}"
            );
        }
    }

    #[tokio::test]
    async fn run_mode_resolution_replays_the_latest_history_instruction() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = Utf8PathBuf::from_path_buf(temp.keep().join("data")).expect("utf8 data dir");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir: data_dir.clone(),
        };
        let sqlite = SqliteStore::open(&paths).expect("store");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "test", "none")
            .await
            .expect("project");
        let session_id = store
            .session_repo()
            .create_session(NewSession {
                project_id,
                title: "persistent collaboration mode".to_string(),
                cwd: data_dir,
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("session")
            .id;
        let session_service = crate::session::SessionService::new(store);
        session_service
            .set_collaboration_mode(session_id, ModeKind::Plan)
            .await
            .expect("persist plan mode")
            .expect("mode instruction");

        let mode = super::resolve_session_collaboration_mode(&session_service, session_id)
            .await
            .expect("resolve mode for resumed run");
        assert_eq!(mode.kind, ModeKind::Plan);
        assert!(mode.developer_instructions.is_some());
    }

    #[test]
    fn retained_root_scope_supports_many_fresh_successful_continuation_turns() {
        let root_scope = crate::runtime::RunControl::new();
        let (tree, first_execution) = crate::runtime::AgentControl::with_root_control(
            crate::session::SessionId::new(),
            1,
            root_scope.clone(),
        )
        .expect("agent tree");
        let mut execution = first_execution;
        let mut completed_controls = Vec::new();

        for completed_turn in 0..6 {
            let turn_control = execution.run_control();
            assert!(!turn_control.same_owner(&root_scope));
            assert!(
                completed_controls
                    .iter()
                    .all(|prior: &crate::runtime::RunControl| !prior.same_owner(&turn_control))
            );
            assert!(turn_control.seal_success());
            completed_controls.push(turn_control);
            tree.complete_execution(
                execution,
                crate::runtime::InactiveAgentStatus::Completed(None),
                None,
            )
            .expect("complete root turn");
            if completed_turn == 5 {
                break;
            }
            execution = match tree
                .try_acquire_root_continuation(root_scope.clone())
                .expect("continuation outcome")
            {
                crate::runtime::AgentRootContinuationOutcome::Admitted(execution) => execution,
                crate::runtime::AgentRootContinuationOutcome::Blocked
                | crate::runtime::AgentRootContinuationOutcome::NotReady
                | crate::runtime::AgentRootContinuationOutcome::Invalid => {
                    panic!("retained root task scope rejected continuation turn {completed_turn}")
                }
            };
        }

        assert_eq!(completed_controls.len(), 6);
        assert_eq!(root_scope.cause(), None);
        assert!(!root_scope.success_is_sealed());
        assert!(!tree.tree_is_cancelled());
        assert!(tree.is_quiescent().expect("tree quiescence"));
    }

    #[tokio::test]
    async fn invalid_turn_model_fails_before_durable_run_admission() {
        let mut config = ResolvedConfig::default();
        config.model.model.clear();
        config.model.base_url = "http://local".to_string();
        config.model.provider_profile = ProviderProfile::OpenAiCompatible;
        config.multi_agent.enabled = false;

        let (run_service, store, workspace, _process_agent_runtime) =
            run_service_fixture(config.clone()).await;
        let run_control = crate::runtime::RunControl::new();
        let mut renderer = crate::cli::HumanRenderer::new();
        let mut prompt = NoPrompt;

        let error = run_service
            .execute(
                crate::app::AppCommand::Run(crate::app::RunRequest {
                    prompt: "exercise invalid turn policy".to_string(),
                    session_id: None,
                    continue_last: false,
                    title: Some("policy failure".to_string()),
                    cwd: workspace.cwd.clone(),
                    config: crate::app::RunConfigInput::Layered {
                        model: String::new(),
                        base_url: String::new(),
                        config_override: None,
                    },
                    output_mode: crate::cli::OutputMode::Human,
                    show_reasoning_summary: false,
                    prompt_dispatch: None,
                    editor_context: None,
                    review_request: None,
                    image_paths: Vec::new(),
                    run_control: run_control.clone(),
                    session_access_mode_adoption: None,
                    agent_confirmation: None,
                    agent_context: None,
                    admission_kind: crate::app::RunAdmissionKind::NewUserRun,
                    expected_active_turn: crate::session::ActiveTurnExpectation::initial_idle(),
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("blank model must reject the run");

        assert!(error.to_string().contains("model.model` must not be empty"));
        assert!(matches!(
            run_control.cause(),
            Some(crate::runtime::RunCancellationCause::Failure(message))
                if message.contains("model.model` must not be empty")
        ));
        let sessions = store
            .session_repo()
            .list_sessions(workspace.project_id, 10)
            .await
            .expect("sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].status, crate::session::SessionStatus::Idle);
        assert!(
            !store
                .session_repo()
                .has_fresh_run_admission(sessions[0].id)
                .await
                .expect("admission state")
        );
        assert!(
            store
                .protocol_event_store()
                .list_history_items_for_session(sessions[0].id)
                .expect("history")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn top_level_run_rejects_a_retained_sub_agent_session() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _process_agent_runtime) =
            run_service_fixture(config.clone()).await;
        let root = run_service
            .session_service
            .start_or_resume(
                crate::session::SessionStartRequest {
                    selector: crate::session::SessionSelector::New,
                    title: Some("root".to_string()),
                    cwd: workspace.cwd.clone(),
                    model: config.model.model.clone(),
                    base_url: config.model.base_url.clone(),
                    access_mode: config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &config.model,
                    )),
                },
                workspace.clone(),
            )
            .await
            .expect("root session");
        let child = run_service
            .session_service
            .start_or_resume(
                crate::session::SessionStartRequest {
                    selector: crate::session::SessionSelector::New,
                    title: Some("child".to_string()),
                    cwd: workspace.cwd.clone(),
                    model: config.model.model.clone(),
                    base_url: config.model.base_url.clone(),
                    access_mode: config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &config.model,
                    )),
                },
                workspace.clone(),
            )
            .await
            .expect("child session");
        store
            .session_repo()
            .insert_session_spawn_edge(
                root.session.id,
                root.session.id,
                child.session.id,
                "/root/worker",
                "worker",
            )
            .await
            .expect("retained child edge");
        let run_control = crate::runtime::RunControl::new();
        let mut renderer = crate::cli::HumanRenderer::new();
        let mut prompt = NoPrompt;

        let error = run_service
            .execute(
                crate::app::AppCommand::Run(crate::app::RunRequest {
                    prompt: "incorrect top-level resume".to_string(),
                    session_id: Some(child.session.id),
                    continue_last: false,
                    title: None,
                    cwd: workspace.cwd.clone(),
                    config: crate::app::RunConfigInput::Resolved(config),
                    output_mode: crate::cli::OutputMode::Human,
                    show_reasoning_summary: false,
                    prompt_dispatch: None,
                    editor_context: None,
                    review_request: None,
                    image_paths: Vec::new(),
                    run_control,
                    session_access_mode_adoption: None,
                    agent_confirmation: None,
                    agent_context: None,
                    admission_kind: crate::app::RunAdmissionKind::NewUserRun,
                    expected_active_turn: crate::session::ActiveTurnExpectation::initial_idle(),
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("retained child cannot become a root run");

        assert!(error.to_string().contains("retained sub-agent"));
        assert!(error.to_string().contains("resume its root task"));
        assert!(
            !store
                .session_repo()
                .has_fresh_run_admission(child.session.id)
                .await
                .expect("child admission state")
        );
    }

    #[tokio::test]
    async fn external_steer_and_interrupt_cannot_bypass_an_active_child_owner() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _process_agent_runtime) =
            run_service_fixture(config.clone()).await;
        let (root, child) = retained_child_fixture(&run_service, &store, &workspace, &config).await;
        let child_turn_id = crate::protocol::TurnId::new();
        let child_admission = store
            .session_repo()
            .admit_session_turn(child.id, child_turn_id)
            .await
            .expect("child admission")
            .expect("active child turn");
        let mut renderer = crate::cli::HumanRenderer::new();
        let mut prompt = NoPrompt;

        let steer_error = run_service
            .execute(
                crate::app::AppCommand::SessionSteer(crate::app::SessionSteerRequest {
                    session_id: child.id,
                    prompt: "external steer".to_string(),
                    cwd: workspace.cwd.clone(),
                    image_paths: Vec::new(),
                    client_user_message_id: None,
                    expected_active_turn: crate::session::ActiveTurnExpectation::Turn {
                        turn_id: child_turn_id,
                        revision: child_admission.admission_revision,
                    },
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("retained child steer requires its agent owner");
        assert!(steer_error.to_string().contains("retained sub-agent"));
        assert!(steer_error.to_string().contains("steered directly"));
        assert!(
            store
                .protocol_event_store()
                .list_history_items_for_session(child.id)
                .expect("child history")
                .iter()
                .all(|item| !matches!(
                    item.payload,
                    crate::protocol::HistoryItemPayload::SteerTurn { .. }
                ))
        );

        let interrupt_error = run_service
            .execute(
                crate::app::AppCommand::SessionInterrupt(crate::app::SessionInterruptRequest {
                    session_id: child.id,
                    expected_turn_id: child_turn_id,
                    expected_admission_revision: child_admission.admission_revision,
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("retained child interrupt requires its agent owner");
        assert!(interrupt_error.to_string().contains("interrupted directly"));
        assert_eq!(
            store
                .session_repo()
                .get_session(child.id)
                .await
                .expect("active child")
                .status,
            crate::session::SessionStatus::Running
        );

        for (forged_root, forged_path, forged_child) in [
            (crate::session::SessionId::new(), "/root/worker", child.id),
            (root.id, "/root/forged", child.id),
            (root.id, "/root/worker", crate::session::SessionId::new()),
        ] {
            assert!(
                run_service
                    .interrupt_agent_turn_exact(
                        forged_root,
                        forged_path,
                        forged_child,
                        child_turn_id,
                        child_admission.admission_revision,
                    )
                    .await
                    .is_err(),
                "forged Sub Agent lineage must fail closed"
            );
            assert_eq!(
                store
                    .session_repo()
                    .fresh_running_turn_for_session(child.id)
                    .await
                    .expect("unchanged child owner"),
                Some(child_turn_id)
            );
        }

        assert!(
            run_service
                .interrupt_agent_turn_exact(
                    root.id,
                    "/root/worker",
                    child.id,
                    child_turn_id,
                    child_admission.admission_revision,
                )
                .await
                .expect("exact child interrupt")
        );
        assert!(
            store
                .session_repo()
                .durable_terminal_for_turn(child.id, child_turn_id)
                .await
                .expect("exact child terminal")
                .is_none(),
            "the interrupt request must not terminalize ahead of the retained child owner"
        );
        assert!(matches!(
            store
                .session_repo()
                .renew_admitted_run_lease(child.id, child_admission.admission_id, child_turn_id,)
                .await
                .expect("child owner observes exact interrupt"),
            crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome::InterruptRequested(
                crate::protocol::TurnInterruptionCause::AgentInterrupted
            )
        ));
    }

    #[tokio::test]
    async fn retained_child_goal_reads_are_visible_but_direct_and_slash_mutations_are_rejected() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _process_agent_runtime) =
            run_service_fixture(config.clone()).await;
        let (_root, child) =
            retained_child_fixture(&run_service, &store, &workspace, &config).await;
        store
            .session_repo()
            .replace_thread_goal(
                child.id,
                "owner-controlled goal",
                ThreadGoalStatus::Active,
                None,
            )
            .await
            .expect("child goal");
        let mut renderer = crate::cli::HumanRenderer::new();
        let mut prompt = NoPrompt;

        let direct_get = run_service
            .execute(
                crate::app::AppCommand::SessionGoalGet(crate::app::SessionGoalGetRequest {
                    session_id: child.id,
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect("root-visible goal read");
        assert!(matches!(
            direct_get,
            crate::app::AppCommandOutcome::ControlCompleted
        ));
        let slash_get = run_service
            .execute(
                crate::app::AppCommand::Run(control_run_request(
                    config.clone(),
                    &workspace,
                    child.id,
                    "/goal",
                )),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect("root-visible slash goal read");
        assert!(matches!(
            slash_get,
            crate::app::AppCommandOutcome::ControlCompleted
        ));

        let direct_set_error = run_service
            .execute(
                crate::app::AppCommand::SessionGoalSet(crate::app::SessionGoalSetRequest {
                    session_id: child.id,
                    expected_active_turn: crate::session::ActiveTurnExpectation::initial_idle(),
                    objective: Some("external replacement".to_string()),
                    status: None,
                    token_budget: None,
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("direct child goal mutation requires its agent owner");
        assert!(
            direct_set_error
                .to_string()
                .contains("have its goal changed")
        );
        let slash_clear_error = run_service
            .execute(
                crate::app::AppCommand::Run(control_run_request(
                    config,
                    &workspace,
                    child.id,
                    "/goal clear",
                )),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("slash child goal mutation requires its agent owner");
        assert!(
            slash_clear_error
                .to_string()
                .contains("have its goal changed")
        );
        assert_eq!(
            store
                .session_repo()
                .get_thread_goal(child.id)
                .await
                .expect("retained child goal")
                .expect("goal remains")
                .objective,
            "owner-controlled goal"
        );
    }

    #[tokio::test]
    async fn direct_goal_set_and_clear_reject_stale_idle_turn_and_revision_owners() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _agent_runtime) =
            run_service_fixture(config.clone()).await;
        let (root, _child) =
            retained_child_fixture(&run_service, &store, &workspace, &config).await;
        store
            .session_repo()
            .replace_thread_goal(
                root.id,
                "preserve exact goal",
                ThreadGoalStatus::Active,
                None,
            )
            .await
            .expect("initial goal");
        let stale_idle = run_service
            .session_service
            .active_turn_expectation_for_session(root.id)
            .await
            .expect("initial expectation")
            .expect("persisted session expectation");
        let turn_id = crate::protocol::TurnId::new();
        let admission = store
            .session_repo()
            .admit_session_turn(root.id, turn_id)
            .await
            .expect("replacement turn admission")
            .expect("replacement turn admitted");
        let mut renderer = crate::cli::HumanRenderer::new();
        let mut prompt = NoPrompt;

        let set_error = run_service
            .execute(
                crate::app::AppCommand::SessionGoalSet(crate::app::SessionGoalSetRequest {
                    session_id: root.id,
                    expected_active_turn: stale_idle,
                    objective: Some("must not replace".to_string()),
                    status: None,
                    token_budget: None,
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("Idle(A) cannot mutate the goal while Turn(B) is running");
        assert!(set_error.to_string().contains("active-turn owner changed"));
        assert_eq!(
            store
                .session_repo()
                .get_thread_goal(root.id)
                .await
                .expect("goal after rejected set")
                .expect("preserved goal")
                .objective,
            "preserve exact goal"
        );

        let completed = terminal_event(root.id, crate::protocol::TurnTerminalOutcome::Completed);
        assert!(matches!(
            store
                .session_repo()
                .settle_admitted_turn_with_protocol_event(
                    root.id,
                    admission.admission_id,
                    &completed,
                    turn_id,
                    None,
                    None,
                )
                .await
                .expect("complete replacement turn"),
            crate::storage::session_repo::AdmittedTerminalSettlement::Applied { .. }
        ));
        let clear_error = run_service
            .execute(
                crate::app::AppCommand::SessionGoalClear(crate::app::SessionGoalClearRequest {
                    session_id: root.id,
                    expected_active_turn: stale_idle,
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("Idle(A) cannot clear the goal after terminal Idle(B) wins");
        assert!(
            clear_error
                .to_string()
                .contains("active-turn owner changed")
        );
        assert_eq!(
            store
                .session_repo()
                .get_thread_goal(root.id)
                .await
                .expect("goal after rejected clear")
                .expect("preserved goal")
                .objective,
            "preserve exact goal"
        );
    }

    #[tokio::test]
    async fn run_kind_rejects_active_turn_before_every_goal_slash_shortcut() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _process_agent_runtime) =
            run_service_fixture(config.clone()).await;
        let session = run_service
            .session_service
            .start_or_resume(
                crate::session::SessionStartRequest {
                    selector: crate::session::SessionSelector::New,
                    title: Some("run-kind goal guard".to_string()),
                    cwd: workspace.cwd.clone(),
                    model: config.model.model.clone(),
                    base_url: config.model.base_url.clone(),
                    access_mode: config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &config.model,
                    )),
                },
                workspace.clone(),
            )
            .await
            .expect("session");
        store
            .session_repo()
            .replace_thread_goal(
                session.session.id,
                "unchanged goal",
                ThreadGoalStatus::Active,
                None,
            )
            .await
            .expect("goal");
        let captured_turn_id = crate::protocol::TurnId::new();
        let mut renderer = crate::cli::HumanRenderer::new();
        let mut prompt = NoPrompt;

        for slash_prompt in ["/goal", "/goal clear", "/goal pause", "/goal resume"] {
            let mut request =
                control_run_request(config.clone(), &workspace, session.session.id, slash_prompt);
            request.expected_active_turn = crate::session::ActiveTurnExpectation::Turn {
                turn_id: captured_turn_id,
                revision: 0,
            };
            let error = run_service
                .execute(
                    crate::app::AppCommand::Run(request),
                    &mut renderer,
                    &mut prompt,
                )
                .await
                .expect_err("Run with an active-turn owner must reject before slash handling");
            assert!(error.to_string().contains("exact session-steer command"));

            let goal = store
                .session_repo()
                .get_thread_goal(session.session.id)
                .await
                .expect("unchanged goal")
                .expect("goal remains");
            assert_eq!(goal.objective, "unchanged goal");
            assert_eq!(goal.status, ThreadGoalStatus::Active);
        }
    }

    #[tokio::test]
    async fn external_stop_and_steer_commands_reject_a_captured_turn_after_replacement() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _process_agent_runtime) =
            run_service_fixture(config.clone()).await;
        let session = run_service
            .session_service
            .start_or_resume(
                crate::session::SessionStartRequest {
                    selector: crate::session::SessionSelector::New,
                    title: Some("exact external mutation target".to_string()),
                    cwd: workspace.cwd.clone(),
                    model: config.model.model.clone(),
                    base_url: config.model.base_url.clone(),
                    access_mode: config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &config.model,
                    )),
                },
                workspace.clone(),
            )
            .await
            .expect("session");
        let repository = store.session_repo();
        repository
            .replace_thread_goal(
                session.session.id,
                "goal must remain unchanged",
                ThreadGoalStatus::Active,
                None,
            )
            .await
            .expect("goal");
        let turn_a = crate::protocol::TurnId::new();
        let admitted_a = repository
            .admit_session_turn(session.session.id, turn_a)
            .await
            .expect("admit A")
            .expect("A admitted");
        let admission_a = admitted_a.admission_id;
        let revision_a = admitted_a.admission_revision;
        assert_eq!(
            commit_completed_turn(&store, session.session.id, admission_a, turn_a).await,
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        let turn_b = crate::protocol::TurnId::new();
        let admitted_b = repository
            .admit_session_turn(session.session.id, turn_b)
            .await
            .expect("admit B")
            .expect("B admitted");
        let admission_b = admitted_b.admission_id;

        let mut renderer = crate::cli::HumanRenderer::new();
        let mut prompt = NoPrompt;
        let stop_error = run_service
            .execute(
                crate::app::AppCommand::SessionInterrupt(crate::app::SessionInterruptRequest {
                    session_id: session.session.id,
                    expected_turn_id: turn_a,
                    expected_admission_revision: revision_a,
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("stale A Stop must reject replacement B");
        assert!(
            stop_error
                .to_string()
                .contains("no longer owns the captured root turn")
        );

        let steer_error = run_service
            .execute(
                crate::app::AppCommand::SessionSteer(crate::app::SessionSteerRequest {
                    session_id: session.session.id,
                    prompt: "stale steer".to_string(),
                    cwd: workspace.cwd.clone(),
                    image_paths: Vec::new(),
                    client_user_message_id: Some("stale-a".to_string()),
                    expected_active_turn: crate::session::ActiveTurnExpectation::Turn {
                        turn_id: turn_a,
                        revision: revision_a,
                    },
                }),
                &mut renderer,
                &mut prompt,
            )
            .await
            .expect_err("stale A steer must reject replacement B");
        assert!(
            steer_error.to_string().contains("expected active turn"),
            "the exact steer owner must reject replacement B"
        );
        assert_eq!(
            repository
                .fresh_running_turn_for_session(session.session.id)
                .await
                .expect("replacement remains readable"),
            Some(turn_b)
        );
        assert!(
            repository
                .durable_terminal_for_turn(session.session.id, turn_b)
                .await
                .expect("replacement terminal lookup")
                .is_none(),
            "neither stale command may terminalize replacement B"
        );
        assert!(
            store
                .protocol_event_store()
                .list_history_items_for_session(session.session.id)
                .expect("history")
                .iter()
                .all(|item| !matches!(
                    item.payload,
                    crate::protocol::HistoryItemPayload::SteerTurn { .. }
                )),
            "the stale steer must not be stored against replacement B"
        );

        for slash_prompt in ["/goal clear", "/goal pause", "/goal resume"] {
            let mut request =
                control_run_request(config.clone(), &workspace, session.session.id, slash_prompt);
            request.expected_active_turn = crate::session::ActiveTurnExpectation::Idle {
                latest_turn_id: Some(turn_a),
                revision: revision_a,
            };
            let error = run_service
                .execute(
                    crate::app::AppCommand::Run(request),
                    &mut renderer,
                    &mut prompt,
                )
                .await
                .expect_err("stale Idle(A) goal mutation must reject running B");
            assert!(error.to_string().contains("active-turn owner changed"));
        }
        assert_eq!(
            repository
                .get_thread_goal(session.session.id)
                .await
                .expect("goal after running replacement")
                .expect("goal remains")
                .status,
            ThreadGoalStatus::Active
        );

        assert_eq!(
            commit_completed_turn(&store, session.session.id, admission_b, turn_b).await,
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        for slash_prompt in ["/goal clear", "/goal pause", "/goal resume"] {
            let mut request =
                control_run_request(config.clone(), &workspace, session.session.id, slash_prompt);
            request.expected_active_turn = crate::session::ActiveTurnExpectation::Idle {
                latest_turn_id: Some(turn_a),
                revision: revision_a,
            };
            let error = run_service
                .execute(
                    crate::app::AppCommand::Run(request),
                    &mut renderer,
                    &mut prompt,
                )
                .await
                .expect_err("stale Idle(A) goal mutation must reject terminal Idle(B)");
            assert!(error.to_string().contains("active-turn owner changed"));
        }
        let goal = repository
            .get_thread_goal(session.session.id)
            .await
            .expect("goal after terminal replacement")
            .expect("goal remains");
        assert_eq!(goal.objective, "goal must remain unchanged");
        assert_eq!(goal.status, ThreadGoalStatus::Active);
    }

    #[tokio::test]
    async fn inactive_goal_ends_preclaimed_continuation_without_admission_or_failure() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _process_agent_runtime) =
            run_service_fixture(config.clone()).await;
        let session = run_service
            .session_service
            .start_or_resume(
                crate::session::SessionStartRequest {
                    selector: crate::session::SessionSelector::New,
                    title: Some("inactive goal continuation".to_string()),
                    cwd: workspace.cwd.clone(),
                    model: config.model.model.clone(),
                    base_url: config.model.base_url.clone(),
                    access_mode: config.permissions.access_mode,
                    provider_connection: Some(SessionProviderConnection::from_model_config(
                        &config.model,
                    )),
                },
                workspace.clone(),
            )
            .await
            .expect("session");
        let root_scope = crate::runtime::RunControl::new();
        let confirmation = crate::cli::SharedConfirmationPrompt::new(NoPrompt);
        let agent_runtime = run_service.agent_runtime().expect("process agent runtime");
        let first_execution = agent_runtime
            .begin_root(
                &session,
                Arc::new(
                    ResolvedTurnConfig::capture(config.clone()).expect("valid test turn config"),
                ),
                confirmation.clone(),
                root_scope.clone(),
            )
            .await
            .expect("first root execution");
        let turn_id = crate::protocol::TurnId::new();
        let admission = store
            .session_repo()
            .admit_session_turn(session.session.id, turn_id)
            .await
            .expect("durable first-turn admission")
            .expect("first turn admitted");
        let admission_id = admission.admission_id;
        let admission_revision = admission.admission_revision;
        first_execution
            .context
            .bind_durable_turn_owner(admission_id, turn_id, admission_revision)
            .expect("bind durable first-turn owner");
        assert_eq!(
            commit_completed_turn(&store, session.session.id, admission_id, turn_id).await,
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        assert!(first_execution.run_control().seal_success());
        agent_runtime.complete_root(
            first_execution,
            &Ok(successful_run_summary(session.session.id, turn_id)),
            None,
        );
        let continuation = match agent_runtime
            .begin_root_continuation(
                session.session.id,
                root_scope.clone(),
                Some(confirmation.clone()),
            )
            .expect("continuation claim")
        {
            crate::app::agent_runtime::AgentRuntimeContinuationOutcome::Admitted(execution) => {
                execution
            }
            crate::app::agent_runtime::AgentRuntimeContinuationOutcome::Blocked
            | crate::app::agent_runtime::AgentRuntimeContinuationOutcome::NotReady
            | crate::app::agent_runtime::AgentRuntimeContinuationOutcome::Invalid => {
                panic!("continuation was not admitted")
            }
        };
        let mut renderer = crate::cli::HumanRenderer::new();
        let mut prompt = NoPrompt;
        let mut continuation_request = crate::app::RunRequest {
            prompt: "/goal clear".to_string(),
            session_id: Some(session.session.id),
            continue_last: false,
            title: None,
            cwd: workspace.cwd.clone(),
            config: crate::app::RunConfigInput::Layered {
                model: String::new(),
                base_url: String::new(),
                config_override: None,
            },
            output_mode: crate::cli::OutputMode::Human,
            show_reasoning_summary: false,
            prompt_dispatch: None,
            editor_context: None,
            review_request: None,
            image_paths: Vec::new(),
            run_control: root_scope.clone(),
            session_access_mode_adoption: None,
            agent_confirmation: Some(confirmation),
            agent_context: None,
            admission_kind: crate::app::RunAdmissionKind::RootContinuation {
                predecessor_turn_id: turn_id,
                predecessor_revision: admission_revision,
            },
            expected_active_turn: crate::session::ActiveTurnExpectation::Idle {
                latest_turn_id: Some(turn_id),
                revision: admission_revision,
            },
        };
        assert!(
            super::ensure_run_admission_contract(&continuation_request, Some(&continuation),)
                .expect_err("an internal continuation cannot reinterpret slash text")
                .to_string()
                .contains("direct user mutation payload")
        );
        assert!(
            store
                .session_repo()
                .get_thread_goal(session.session.id)
                .await
                .expect("goal remains untouched")
                .is_none()
        );
        continuation_request.prompt.clear();
        let outcome = run_service
            .execute_single_run(
                continuation_request,
                &mut renderer,
                &mut prompt,
                Some(continuation),
            )
            .await
            .expect("inactive goal outcome");

        assert!(matches!(outcome, super::SingleRunOutcome::IdleGoalInactive));
        assert_eq!(
            store
                .session_repo()
                .get_session(session.session.id)
                .await
                .expect("session after inactive continuation")
                .status,
            crate::session::SessionStatus::Completed
        );
        assert!(
            !store
                .session_repo()
                .has_fresh_run_admission(session.session.id)
                .await
                .expect("no inactive admission")
        );
        assert_eq!(root_scope.cause(), None);
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            agent_runtime.wait_for_tree_quiescence(session.session.id),
        )
        .await
        .expect("bounded tree quiescence wait")
        .expect("tree quiescence");
    }

    fn successful_run_summary(
        session_id: crate::session::SessionId,
        turn_id: crate::protocol::TurnId,
    ) -> crate::session::RunSummary {
        crate::session::RunSummary::from_terminal(
            session_id,
            turn_id,
            crate::session::DurableTurnTerminal {
                outcome: crate::protocol::TurnTerminalOutcome::Completed,
                final_response_id: None,
                tool_call_count: 0,
                failed_tool_count: 0,
                change_count: 0,
                metrics: Default::default(),
            },
        )
    }

    #[test]
    fn admission_release_error_cannot_reverse_durable_success() {
        let session_id = crate::session::SessionId::new();
        let summary = successful_run_summary(session_id, crate::protocol::TurnId::new());
        let reconciled = super::reconcile_admitted_run_release(
            Ok(summary),
            Err(crate::error::StorageError::Message(
                "release write failed".to_string(),
            )),
            AdmissionId::new(),
        )
        .expect("durable success remains observable");

        assert_eq!(reconciled.session_id(), session_id);
        assert_eq!(
            reconciled.status(),
            crate::session::SessionStatus::Completed
        );
    }

    #[tokio::test]
    async fn admitted_run_rejects_a_summary_owned_by_another_turn() {
        let (store, session_id, admission_id, admitted_turn_id) =
            heartbeat_active_turn_fixture("wrong summary turn").await;
        let wrong_turn_id = crate::protocol::TurnId::new();
        assert_ne!(wrong_turn_id, admitted_turn_id);
        let run_control = crate::runtime::RunControl::new();
        let failure = super::finish_admitted_run(
            &store,
            session_id,
            admission_id,
            admitted_turn_id,
            &run_control,
            Ok(successful_run_summary(session_id, wrong_turn_id)),
            Ok(()),
        )
        .await
        .expect("wrong-turn summary must return the admitted turn's durable failure");
        assert!(matches!(
            &failure.terminal().outcome,
            crate::protocol::TurnTerminalOutcome::Failed { error }
                if error.contains("summary identity mismatch")
        ));
        assert_eq!(
            store
                .session_repo()
                .get_session(session_id)
                .await
                .expect("failed admitted session")
                .status,
            crate::session::SessionStatus::Failed
        );
        assert!(
            store
                .session_repo()
                .durable_terminal_for_turn(session_id, admitted_turn_id)
                .await
                .expect("admitted terminal lookup")
                .is_some()
        );
        assert!(
            store
                .session_repo()
                .durable_terminal_for_turn(session_id, wrong_turn_id)
                .await
                .expect("wrong terminal lookup")
                .is_none()
        );
    }

    async fn commit_completed_turn(
        store: &StoreBundle,
        session_id: crate::session::SessionId,
        admission_id: AdmissionId,
        turn_id: crate::protocol::TurnId,
    ) -> crate::storage::session_repo::AdmittedTerminalCommit {
        let event = terminal_event(session_id, crate::protocol::TurnTerminalOutcome::Completed);
        store
            .session_repo()
            .terminalize_admitted_turn_with_protocol_event(
                session_id,
                admission_id,
                &event,
                turn_id,
                None,
                None,
            )
            .await
            .expect("terminal commit")
    }

    fn terminal_event(
        session_id: crate::session::SessionId,
        outcome: crate::protocol::TurnTerminalOutcome,
    ) -> crate::session::RunEvent {
        crate::session::RunEvent::TurnTerminal {
            session_id,
            terminal: Box::new(crate::session::DurableTurnTerminal {
                outcome,
                final_response_id: None,
                tool_call_count: 0,
                failed_tool_count: 0,
                change_count: 0,
                metrics: Default::default(),
            }),
        }
    }

    async fn panicking_heartbeat_renewal() -> Result<
        crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome,
        crate::error::StorageError,
    > {
        panic!("injected heartbeat panic")
    }

    async fn gated_panicking_heartbeat_renewal(
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) -> Result<
        crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome,
        crate::error::StorageError,
    > {
        entered.notify_one();
        release.notified().await;
        panic!("injected gated heartbeat panic")
    }

    #[test]
    fn session_model_parameters_are_runtime_inert_except_for_local_context() {
        assert!(super::app_session_model_parameters_are_runtime_inert_fixture_passes());
    }

    #[test]
    fn config_override_wins_over_session_settings() {
        assert!(super::app_config_override_wins_over_session_settings_fixture_passes());
    }

    #[test]
    fn session_settings_remain_when_request_override_is_empty() {
        assert!(super::app_session_settings_remain_when_request_override_is_empty_fixture_passes());
    }

    #[test]
    fn per_run_model_and_base_url_win_over_config_override() {
        assert!(super::app_per_run_model_and_base_url_win_over_config_override_fixture_passes());
    }

    #[test]
    fn parses_goal_slash_controls() {
        assert_eq!(
            super::parse_goal_slash_command("/goal").unwrap(),
            Some(super::GoalSlashCommand::Get)
        );
        assert_eq!(
            super::parse_goal_slash_command("  /goal clear  ").unwrap(),
            Some(super::GoalSlashCommand::Clear)
        );
        assert_eq!(
            super::parse_goal_slash_command("/goal pause").unwrap(),
            Some(super::GoalSlashCommand::SetStatus(ThreadGoalStatus::Paused))
        );
        assert_eq!(
            super::parse_goal_slash_command("/goal resume").unwrap(),
            Some(super::GoalSlashCommand::SetStatus(ThreadGoalStatus::Active))
        );
    }

    #[test]
    fn parses_goal_slash_objective_without_matching_other_commands() {
        assert_eq!(
            super::parse_goal_slash_command("/goal finish the release checklist").unwrap(),
            Some(super::GoalSlashCommand::SetObjective(
                "finish the release checklist".to_string()
            ))
        );
        assert_eq!(
            super::parse_goal_slash_command("/goalkeeper").unwrap(),
            None
        );
        assert_eq!(
            super::parse_goal_slash_command("/other goal").unwrap(),
            None
        );
    }

    #[test]
    fn rejects_goal_edit_without_surface_editor() {
        assert!(super::parse_goal_slash_command("/goal edit").is_err());
    }

    #[test]
    fn goal_idle_continuation_policy_matches_goal_commands() {
        assert!(super::allows_goal_idle_continuation_after_run("build the feature").unwrap());
        assert!(
            super::allows_goal_idle_continuation_after_run("/goal finish the release checklist")
                .unwrap()
        );
        assert!(super::allows_goal_idle_continuation_after_run("/goal resume").unwrap());
        assert!(!super::allows_goal_idle_continuation_after_run("/goal").unwrap());
        assert!(!super::allows_goal_idle_continuation_after_run("/goal clear").unwrap());
        assert!(!super::allows_goal_idle_continuation_after_run("/goal pause").unwrap());
    }

    #[tokio::test]
    async fn every_post_admission_setup_error_settles_the_owned_run() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = Utf8PathBuf::from_path_buf(temp.keep().join("data")).expect("utf8 data dir");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir: data_dir.clone(),
        };
        let sqlite = SqliteStore::open(&paths).expect("store");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "test", "none")
            .await
            .expect("project");

        for setup_stage in [
            "active run registration",
            "goal setup",
            "harness recorder setup",
            "active turn registration",
            "canonical turn setup",
        ] {
            let session = store
                .session_repo()
                .create_session(NewSession {
                    project_id,
                    title: setup_stage.to_string(),
                    cwd: data_dir.clone(),
                    model: "model".to_string(),
                    base_url: "http://localhost:1234".to_string(),
                    access_mode: crate::config::AccessMode::AutoReview,
                    provider_connection: None,
                })
                .await
                .expect("session");
            let turn_id = crate::protocol::TurnId::new();
            let admission_id = store
                .session_repo()
                .admit_session_turn(session.id, turn_id)
                .await
                .expect("admission")
                .expect("admitted")
                .admission_id;
            let summary = super::settle_admitted_run_result(
                &store,
                session.id,
                admission_id,
                turn_id,
                None,
                Err(crate::error::AppRunError::Message(format!(
                    "{setup_stage} failed"
                ))),
            )
            .await
            .expect("post-admission setup failure has a typed durable terminal");

            assert_eq!(summary.status(), crate::session::SessionStatus::Failed);
            assert!(matches!(
                &summary.terminal().outcome,
                crate::protocol::TurnTerminalOutcome::Failed { error }
                    if error.contains(setup_stage)
            ));
            assert_eq!(
                store
                    .session_repo()
                    .get_session(session.id)
                    .await
                    .expect("settled session")
                    .status,
                crate::session::SessionStatus::Failed
            );
            assert!(
                store
                    .session_repo()
                    .admit_session_turn(session.id, crate::protocol::TurnId::new())
                    .await
                    .expect("readmission")
                    .is_some(),
                "{setup_stage} must release durable admission ownership"
            );
        }
    }

    #[tokio::test]
    async fn exact_interrupt_request_replaces_unrelated_fallback_failure_for_root_and_child() {
        let config = ResolvedConfig::default();
        let (run_service, store, workspace, _agent_runtime) =
            run_service_fixture(config.clone()).await;
        let (root, child) = retained_child_fixture(&run_service, &store, &workspace, &config).await;

        for (session_id, cause) in [
            (root.id, crate::protocol::TurnInterruptionCause::UserStop),
            (
                child.id,
                crate::protocol::TurnInterruptionCause::AgentInterrupted,
            ),
        ] {
            let turn_id = crate::protocol::TurnId::new();
            let admission = store
                .session_repo()
                .admit_session_turn(session_id, turn_id)
                .await
                .expect("admission")
                .expect("admitted turn");
            assert_eq!(
                run_service
                    .session_service
                    .request_exact_execution_interrupt(
                        session_id,
                        turn_id,
                        admission.admission_revision,
                        cause,
                    )
                    .await
                    .expect("record exact interrupt before fallback settlement"),
                crate::session::ExactExecutionInterruptRequestOutcome::Recorded
            );

            let summary = super::settle_admitted_run_result(
                &store,
                session_id,
                admission.admission_id,
                turn_id,
                Some(crate::runtime::RunCancellationCause::Failure(
                    "unrelated setup failure".to_string(),
                )),
                Err(crate::error::AppRunError::Message(
                    "unrelated setup failure".to_string(),
                )),
            )
            .await
            .expect("the terminal transaction returns its authoritative interrupt");
            assert!(matches!(
                summary.terminal().outcome,
                crate::protocol::TurnTerminalOutcome::Interrupted { cause: actual }
                    if actual == cause
            ));
            assert!(matches!(
                store
                    .session_repo()
                    .durable_terminal_for_turn(session_id, turn_id)
                    .await
                    .expect("durable terminal read")
                    .expect("durable terminal")
                    .outcome,
                crate::protocol::TurnTerminalOutcome::Interrupted { cause: actual }
                    if actual == cause
            ));
            let runtime_terminals = store
                .protocol_event_store()
                .list_runtime_events(session_id, turn_id)
                .expect("canonical runtime events")
                .into_iter()
                .filter_map(|event| match event.msg {
                    crate::protocol::RuntimeEventMsg::TurnTerminal { terminal } => Some(terminal),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(runtime_terminals.len(), 1);
            assert!(matches!(
                runtime_terminals[0].outcome,
                crate::protocol::TurnTerminalOutcome::Interrupted { cause: actual }
                    if actual == cause
            ));
            assert_eq!(
                run_service
                    .session_service
                    .request_exact_execution_interrupt(
                        session_id,
                        turn_id,
                        admission.admission_revision,
                        cause,
                    )
                    .await
                    .expect("terminal-first request loses"),
                crate::session::ExactExecutionInterruptRequestOutcome::TargetChanged
            );
        }
    }

    #[tokio::test]
    async fn user_stop_returns_the_durable_interrupted_summary_instead_of_the_unwind_error() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("visible user stop").await;
        let summary = super::settle_admitted_run_result(
            &store,
            session_id,
            admission_id,
            turn_id,
            Some(crate::runtime::RunCancellationCause::Interruption(
                crate::protocol::TurnInterruptionCause::UserStop,
            )),
            Err(crate::error::AppRunError::Message(
                "run admission no longer owns session after stop".to_string(),
            )),
        )
        .await
        .expect("the durable interruption is the client-visible result");

        assert_eq!(summary.status(), crate::session::SessionStatus::Cancelled);
        assert!(matches!(
            summary.terminal().outcome,
            crate::protocol::TurnTerminalOutcome::Interrupted {
                cause: crate::protocol::TurnInterruptionCause::UserStop
            }
        ));
        assert_eq!(
            store
                .session_repo()
                .get_session(session_id)
                .await
                .expect("cancelled session")
                .status,
            crate::session::SessionStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn preclassified_cancellation_wins_when_the_inner_result_is_already_ready() {
        let run_control = crate::runtime::RunControl::new();
        assert!(
            run_control.interrupt(crate::protocol::TurnInterruptionCause::UserStop),
            "precondition: cancellation owns the terminal"
        );

        let result = super::run_admitted_inner_with_cancel_grace(
            &run_control,
            std::future::ready(Ok::<_, crate::error::AppRunError>(7_u8)),
        )
        .await;
        assert!(
            result.is_err(),
            "an immediately-ready success must not overtake an existing cancellation cause"
        );
        assert_eq!(
            run_control.cause(),
            Some(crate::runtime::RunCancellationCause::Interruption(
                crate::protocol::TurnInterruptionCause::UserStop
            ))
        );
    }

    #[tokio::test]
    async fn sealed_success_is_not_rewritten_by_a_late_cancellation_request() {
        let run_control = crate::runtime::RunControl::new();
        let reservation = run_control
            .begin_success_commit()
            .expect("success reservation");
        assert!(reservation.seal());
        assert!(!run_control.interrupt(crate::protocol::TurnInterruptionCause::UserStop));

        assert_eq!(
            super::run_admitted_inner_with_cancel_grace(
                &run_control,
                std::future::ready(Ok::<_, crate::error::AppRunError>(11_u8)),
            )
            .await
            .expect("sealed success"),
            11
        );
        assert!(run_control.success_is_sealed());
    }

    #[tokio::test]
    async fn noncooperative_inner_is_dropped_before_outer_terminal_settlement_can_begin() {
        use std::sync::Mutex;

        struct DropOrder(Arc<Mutex<Vec<&'static str>>>);
        impl Drop for DropOrder {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push("worker_dropped");
            }
        }

        let run_control = crate::runtime::RunControl::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let worker_order = Arc::clone(&order);
        let started = Arc::new(tokio::sync::Notify::new());
        let worker_started = Arc::clone(&started);
        let helper_control = run_control.clone();
        let helper = tokio::spawn(async move {
            super::run_admitted_inner_with_cancel_grace(&helper_control, async move {
                let _drop_order = DropOrder(worker_order);
                worker_started.notify_one();
                std::future::pending::<Result<(), crate::error::AppRunError>>().await
            })
            .await
        });
        started.notified().await;
        assert!(run_control.interrupt(crate::protocol::TurnInterruptionCause::UserStop));
        assert!(helper.await.expect("helper task").is_err());

        order
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push("durable_terminal");
        assert_eq!(
            *order
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec!["worker_dropped", "durable_terminal"],
            "the dropped worker cannot land a later file/tool/storage mutation after terminal truth"
        );
    }

    #[test]
    fn admitted_operational_error_classification_preserves_the_first_terminal_owner() {
        let operational_error = crate::error::AppRunError::Message("provider failed".to_string());

        let open = crate::runtime::RunControl::new();
        super::classify_run_error(&open, &operational_error);
        assert_eq!(
            open.cause(),
            Some(crate::runtime::RunCancellationCause::Failure(
                "provider failed".to_string()
            ))
        );

        let interrupted = crate::runtime::RunControl::new();
        assert!(interrupted.interrupt(crate::protocol::TurnInterruptionCause::UserStop));
        super::classify_run_error(&interrupted, &operational_error);
        assert_eq!(
            interrupted.cause(),
            Some(crate::runtime::RunCancellationCause::Interruption(
                crate::protocol::TurnInterruptionCause::UserStop
            ))
        );

        let superseded = crate::runtime::RunControl::new();
        assert!(superseded.supersede());
        super::classify_run_error(&superseded, &operational_error);
        assert_eq!(
            superseded.cause(),
            Some(crate::runtime::RunCancellationCause::Superseded)
        );

        let success = crate::runtime::RunControl::new();
        let reservation = success.begin_success_commit().expect("success reservation");
        super::classify_run_error(&success, &operational_error);
        assert_eq!(success.cause(), None);
        assert!(reservation.seal());
        assert!(success.success_is_sealed());
    }

    #[test]
    fn root_operational_error_classifies_only_the_exact_root_turn() {
        let root_scope_control = crate::runtime::RunControl::new();
        let (tree, root_execution) = crate::runtime::AgentControl::with_root_control(
            crate::session::SessionId::new(),
            2,
            root_scope_control.clone(),
        )
        .expect("agent tree");
        let root_turn_control = root_execution.run_control();
        let (_, sibling_execution) = tree
            .register_child(
                &crate::runtime::AgentPath::root(),
                "sibling",
                crate::session::SessionId::new(),
                None,
            )
            .expect("sibling");
        let sibling_control = sibling_execution.run_control();
        let failure = crate::runtime::RunCancellationCause::Failure(
            "provider failed before terminal settlement".to_string(),
        );

        // `finish_admitted_run` invokes this synchronous classifier immediately before its
        // awaited durable terminal settlement. A normal root failure owns only that exact turn;
        // detached sibling work remains independently live.
        super::classify_run_error(
            &root_turn_control,
            &crate::error::AppRunError::Message(
                "provider failed before terminal settlement".to_string(),
            ),
        );

        assert_eq!(root_turn_control.cause(), Some(failure.clone()));
        assert_eq!(root_scope_control.cause(), None);
        assert_eq!(sibling_control.cause(), None);
        assert!(!tree.tree_is_cancelled());
        assert!(sibling_control.begin_tool_effect_admission().is_some());
    }

    #[test]
    fn heartbeat_failure_waits_for_the_exact_root_effect_without_closing_a_sibling() {
        let root_scope_control = crate::runtime::RunControl::new();
        let (tree, root_execution) = crate::runtime::AgentControl::with_root_control(
            crate::session::SessionId::new(),
            2,
            root_scope_control.clone(),
        )
        .expect("agent tree");
        let root_turn_control = root_execution.run_control();
        let (_, sibling_execution) = tree
            .register_child(
                &crate::runtime::AgentPath::root(),
                "sibling",
                crate::session::SessionId::new(),
                None,
            )
            .expect("sibling");
        let sibling_control = sibling_execution.run_control();
        let root_effect = root_turn_control
            .begin_tool_effect_admission()
            .expect("root effect reservation");
        let failure = crate::runtime::RunCancellationCause::Failure(
            "heartbeat failed during root effect admission".to_string(),
        );

        super::record_heartbeat_failure(
            &root_turn_control,
            "heartbeat failed during root effect admission".to_string(),
        );

        assert_eq!(root_turn_control.cause(), None);
        assert_eq!(root_scope_control.cause(), None);
        assert_eq!(sibling_control.cause(), None);
        assert!(!tree.tree_is_cancelled());
        assert!(sibling_control.begin_tool_effect_admission().is_some());

        assert_eq!(root_effect.admit(), Err(failure.clone()));
        assert_eq!(root_turn_control.cause(), Some(failure));
    }

    #[tokio::test]
    async fn background_heartbeat_extends_the_admission_while_the_run_is_waiting() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data_dir = Utf8PathBuf::from_path_buf(temp.keep().join("data")).expect("utf8 data dir");
        let paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir: data_dir.clone(),
        };
        let sqlite = SqliteStore::open(&paths).expect("store");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &data_dir, "test", "none")
            .await
            .expect("project");
        let session = store
            .session_repo()
            .create_session(crate::session::NewSession {
                project_id,
                title: "heartbeat".to_string(),
                cwd: data_dir,
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: crate::config::AccessMode::AutoReview,
                provider_connection: None,
            })
            .await
            .expect("session");
        let admitted_at_ms = crate::runtime::SystemClock::now_ms();
        let turn_id = crate::protocol::TurnId::new();
        let admission_id = store
            .session_repo()
            .admit_session_turn_at(session.id, turn_id, admitted_at_ms, 3_000)
            .await
            .expect("admission")
            .expect("admitted")
            .admission_id;

        let run_control = crate::runtime::RunControl::new();
        let heartbeat_stop = tokio_util::sync::CancellationToken::new();
        let heartbeat_repo = store.session_repo();
        let heartbeat_admission_id = admission_id.clone();
        let heartbeat_task = super::spawn_run_admission_heartbeat(
            session.id,
            admission_id,
            run_control.clone(),
            heartbeat_stop.clone(),
            std::time::Duration::from_millis(5),
            move || {
                let repo = heartbeat_repo.clone();
                let admission_id = heartbeat_admission_id.clone();
                async move {
                    repo.renew_admitted_run_lease(session.id, admission_id, turn_id)
                        .await
                }
            },
        );

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if store
                    .session_repo()
                    .has_fresh_run_admission_at(session.id, admitted_at_ms + 5_000)
                    .await
                    .expect("fresh admission")
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("background heartbeat did not extend the lease");
        assert!(!run_control.is_cancelled());
        heartbeat_stop.cancel();
        heartbeat_task
            .expect("heartbeat spawn")
            .stop_and_wait()
            .await
            .expect("heartbeat result");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn heartbeat_progresses_while_foreground_runtime_is_synchronously_blocked() {
        let renewal_count = Arc::new(AtomicUsize::new(0));
        let heartbeat_renewal_count = Arc::clone(&renewal_count);
        let run_control = crate::runtime::RunControl::new();
        let heartbeat_stop = tokio_util::sync::CancellationToken::new();
        let heartbeat_task = super::spawn_run_admission_heartbeat(
            crate::session::SessionId::new(),
            AdmissionId::new(),
            run_control.clone(),
            heartbeat_stop.clone(),
            std::time::Duration::from_millis(5),
            move || {
                heartbeat_renewal_count.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Ok(
                    crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome::Renewed,
                ))
            },
        );

        // Mirrors the synchronous human-confirmation boundary on a current-thread runtime.
        std::thread::sleep(std::time::Duration::from_millis(150));

        assert!(
            renewal_count.load(Ordering::SeqCst) > 0,
            "lease renewal must not depend on the foreground executor making progress"
        );
        assert!(!run_control.is_cancelled());
        heartbeat_stop.cancel();
        heartbeat_task
            .expect("heartbeat spawn")
            .stop_and_wait()
            .await
            .expect("heartbeat result");
    }

    #[tokio::test]
    async fn durable_interrupt_cancels_a_foreground_permission_wait() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("external interrupt heartbeat").await;
        let interrupted = terminal_event(
            session_id,
            crate::protocol::TurnTerminalOutcome::Interrupted {
                cause: crate::protocol::TurnInterruptionCause::UserStop,
            },
        );
        assert_eq!(
            store
                .session_repo()
                .terminalize_admitted_turn_with_protocol_event(
                    session_id,
                    admission_id,
                    &interrupted,
                    turn_id,
                    None,
                    None,
                )
                .await
                .expect("external interrupt"),
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        let run_control = crate::runtime::RunControl::new();

        assert!(matches!(
            super::renew_admitted_run_lease_with_terminal_cancel(
                store.session_repo(),
                session_id,
                admission_id,
                turn_id,
                None,
                run_control.clone(),
                None,
            )
            .await
            .expect("terminal renewal"),
            crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome::Terminal(terminal)
                if terminal.session_status() == crate::session::SessionStatus::Cancelled
        ));
        assert!(run_control.is_cancelled());
        assert_eq!(
            run_control.cause(),
            Some(crate::runtime::RunCancellationCause::Superseded)
        );
    }

    #[tokio::test]
    async fn stop_fenced_heartbeat_preserves_the_typed_interruption_without_a_lease_error() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("typed Stop fence heartbeat").await;
        store
            .session_repo()
            .record_agent_tree_stop_fence_for_observed_turn(
                session_id,
                crate::protocol::TurnInterruptionCause::UserStop,
                turn_id,
            )
            .await
            .expect("record Stop fence")
            .expect("Stop fence");
        let run_control = crate::runtime::RunControl::new();

        assert!(matches!(
            super::renew_admitted_run_lease_with_terminal_cancel(
                store.session_repo(),
                session_id,
                admission_id,
                turn_id,
                None,
                run_control.clone(),
                None,
            )
            .await
            .expect("typed fenced renewal"),
            crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome::StopFenced(
                crate::protocol::TurnTerminalOutcome::Interrupted {
                    cause: crate::protocol::TurnInterruptionCause::UserStop
                }
            )
        ));
        assert_eq!(
            run_control.cause(),
            Some(crate::runtime::RunCancellationCause::Interruption(
                crate::protocol::TurnInterruptionCause::UserStop
            ))
        );
    }

    #[tokio::test]
    async fn own_completed_turn_does_not_cancel_after_terminal_heartbeat_race() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("own completed heartbeat").await;
        assert_eq!(
            commit_completed_turn(&store, session_id, admission_id, turn_id).await,
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        let run_control = crate::runtime::RunControl::new();

        assert!(matches!(
            super::renew_admitted_run_lease_with_terminal_cancel(
                store.session_repo(),
                session_id,
                admission_id,
                turn_id,
                None,
                run_control.clone(),
                None,
            )
            .await
            .expect("terminal renewal"),
            crate::storage::session_repo::RunAdmissionLeaseRenewalOutcome::Terminal(terminal)
                if terminal.session_status() == crate::session::SessionStatus::Completed
        ));
        assert!(!run_control.is_cancelled());
    }

    #[tokio::test]
    async fn terminal_commit_wins_the_heartbeat_barrier_without_reversing_success() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("terminal heartbeat barrier").await;
        let renewal_entered = Arc::new(tokio::sync::Notify::new());
        let allow_renewal = Arc::new(tokio::sync::Notify::new());
        let heartbeat_repo = store.session_repo();
        let heartbeat_admission_id = admission_id.clone();
        let heartbeat_renewal_entered = Arc::clone(&renewal_entered);
        let heartbeat_allow_renewal = Arc::clone(&allow_renewal);
        let run_control = crate::runtime::RunControl::new();
        let heartbeat_task = super::spawn_run_admission_heartbeat(
            session_id,
            admission_id.clone(),
            run_control.clone(),
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_millis(1),
            move || {
                let repo = heartbeat_repo.clone();
                let admission_id = heartbeat_admission_id.clone();
                let renewal_entered = Arc::clone(&heartbeat_renewal_entered);
                let allow_renewal = Arc::clone(&heartbeat_allow_renewal);
                async move {
                    renewal_entered.notify_one();
                    allow_renewal.notified().await;
                    repo.renew_admitted_run_lease(session_id, admission_id, turn_id)
                        .await
                }
            },
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            renewal_entered.notified(),
        )
        .await
        .expect("heartbeat did not reach the terminal barrier");

        let completed_event =
            terminal_event(session_id, crate::protocol::TurnTerminalOutcome::Completed);
        assert_eq!(
            store
                .session_repo()
                .terminalize_admitted_turn_with_protocol_event(
                    session_id,
                    admission_id,
                    &completed_event,
                    turn_id,
                    None,
                    None,
                )
                .await
                .expect("terminal commit"),
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        allow_renewal.notify_one();
        let heartbeat_result = heartbeat_task
            .expect("heartbeat spawn")
            .stop_and_wait()
            .await;
        assert!(!run_control.is_cancelled());
        let completed = super::finish_admitted_run(
            &store,
            session_id,
            admission_id,
            turn_id,
            &run_control,
            Ok(successful_run_summary(session_id, turn_id)),
            heartbeat_result,
        )
        .await
        .expect("graceful heartbeat must not reverse terminal success");
        assert_eq!(completed.status(), crate::session::SessionStatus::Completed);
        assert!(run_control.success_is_sealed());
        assert!(!run_control.interrupt(crate::protocol::TurnInterruptionCause::UserStop));
        assert!(!run_control.is_cancelled());
    }

    #[tokio::test]
    async fn completed_commit_after_heartbeat_error_remains_the_durable_authority() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("heartbeat error before completed commit").await;
        let renewal_entered = Arc::new(tokio::sync::Notify::new());
        let release_error = Arc::new(tokio::sync::Notify::new());
        let heartbeat_renewal_entered = Arc::clone(&renewal_entered);
        let heartbeat_release_error = Arc::clone(&release_error);
        let run_control = crate::runtime::RunControl::new();
        let heartbeat_task = super::spawn_run_admission_heartbeat(
            session_id,
            admission_id.clone(),
            run_control.clone(),
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_millis(1),
            move || {
                let renewal_entered = Arc::clone(&heartbeat_renewal_entered);
                let release_error = Arc::clone(&heartbeat_release_error);
                async move {
                    renewal_entered.notify_one();
                    release_error.notified().await;
                    Err(crate::error::StorageError::Message(
                        "heartbeat failed immediately before completion".to_string(),
                    ))
                }
            },
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            renewal_entered.notified(),
        )
        .await
        .expect("heartbeat did not reach the error barrier");
        release_error.notify_one();
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            run_control.token().cancelled_owned(),
        )
        .await
        .expect("heartbeat error did not cancel the run");
        let heartbeat_result = heartbeat_task
            .expect("heartbeat spawn")
            .stop_and_wait()
            .await;

        assert_eq!(
            commit_completed_turn(&store, session_id, admission_id, turn_id).await,
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        assert_eq!(
            store
                .session_repo()
                .durable_terminal_for_turn(session_id, turn_id)
                .await
                .expect("durable terminal truth")
                .map(|terminal| terminal.session_status()),
            Some(crate::session::SessionStatus::Completed)
        );
        let completed = super::finish_admitted_run(
            &store,
            session_id,
            admission_id,
            turn_id,
            &run_control,
            Ok(successful_run_summary(session_id, turn_id)),
            heartbeat_result,
        )
        .await
        .expect("durable completion must override the heartbeat diagnostic");
        assert_eq!(completed.status(), crate::session::SessionStatus::Completed);
    }

    #[tokio::test]
    async fn completed_commit_before_heartbeat_panic_remains_the_durable_authority() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("completed commit before heartbeat panic").await;
        let renewal_entered = Arc::new(tokio::sync::Notify::new());
        let release_panic = Arc::new(tokio::sync::Notify::new());
        let heartbeat_renewal_entered = Arc::clone(&renewal_entered);
        let heartbeat_release_panic = Arc::clone(&release_panic);
        let run_control = crate::runtime::RunControl::new();
        let heartbeat_task = super::spawn_run_admission_heartbeat(
            session_id,
            admission_id.clone(),
            run_control.clone(),
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_millis(1),
            move || {
                gated_panicking_heartbeat_renewal(
                    Arc::clone(&heartbeat_renewal_entered),
                    Arc::clone(&heartbeat_release_panic),
                )
            },
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            renewal_entered.notified(),
        )
        .await
        .expect("heartbeat did not reach the panic barrier");
        assert_eq!(
            commit_completed_turn(&store, session_id, admission_id, turn_id).await,
            crate::storage::session_repo::AdmittedTerminalCommit::Applied
        );
        release_panic.notify_one();
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            run_control.token().cancelled_owned(),
        )
        .await
        .expect("heartbeat panic did not cancel the run");
        let heartbeat_result = heartbeat_task
            .expect("heartbeat spawn")
            .stop_and_wait()
            .await;

        let completed = super::finish_admitted_run(
            &store,
            session_id,
            admission_id,
            turn_id,
            &run_control,
            Ok(successful_run_summary(session_id, turn_id)),
            heartbeat_result,
        )
        .await
        .expect("durable completion must override the heartbeat panic diagnostic");
        assert_eq!(completed.status(), crate::session::SessionStatus::Completed);
    }

    #[tokio::test]
    async fn heartbeat_error_finished_before_terminal_commit_settles_as_failure() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("heartbeat storage error").await;
        let run_control = crate::runtime::RunControl::new();
        let heartbeat_task = super::spawn_run_admission_heartbeat(
            session_id,
            admission_id.clone(),
            run_control.clone(),
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_millis(1),
            || {
                std::future::ready(Err(crate::error::StorageError::Message(
                    "injected heartbeat storage error".to_string(),
                )))
            },
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            run_control.token().cancelled_owned(),
        )
        .await
        .expect("storage failure did not cancel the run");
        let heartbeat_result = heartbeat_task
            .expect("heartbeat spawn")
            .stop_and_wait()
            .await;
        let failure = super::finish_admitted_run(
            &store,
            session_id,
            admission_id,
            turn_id,
            &run_control,
            Ok(successful_run_summary(session_id, turn_id)),
            heartbeat_result,
        )
        .await
        .expect("heartbeat storage failure must return its durable failed terminal");

        assert!(matches!(
            &failure.terminal().outcome,
            crate::protocol::TurnTerminalOutcome::Failed { error }
                if error.contains("injected heartbeat storage error")
        ));
        assert!(matches!(
            run_control.cause(),
            Some(crate::runtime::RunCancellationCause::Failure(message))
                if message.contains("injected heartbeat storage error")
        ));
        assert_eq!(
            store
                .session_repo()
                .get_session(session_id)
                .await
                .expect("settled session")
                .status,
            crate::session::SessionStatus::Failed
        );
        assert_eq!(
            store
                .session_repo()
                .durable_terminal_for_turn(session_id, turn_id)
                .await
                .expect("failed terminal truth")
                .map(|terminal| terminal.session_status()),
            Some(crate::session::SessionStatus::Failed)
        );
        assert_eq!(
            commit_completed_turn(&store, session_id, admission_id, turn_id).await,
            crate::storage::session_repo::AdmittedTerminalCommit::NotOwned
        );
        assert!(
            store
                .session_repo()
                .admit_session_turn(session_id, crate::protocol::TurnId::new())
                .await
                .expect("readmission")
                .is_some()
        );
    }

    #[tokio::test]
    async fn heartbeat_panic_cancels_and_still_settles_and_releases() {
        let (store, session_id, admission_id, turn_id) =
            heartbeat_active_turn_fixture("heartbeat panic").await;
        let run_control = crate::runtime::RunControl::new();
        let heartbeat_task = super::spawn_run_admission_heartbeat(
            session_id,
            admission_id.clone(),
            run_control.clone(),
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_millis(1),
            panicking_heartbeat_renewal,
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            run_control.token().cancelled_owned(),
        )
        .await
        .expect("heartbeat panic did not cancel the run");
        let heartbeat_result = heartbeat_task
            .expect("heartbeat spawn")
            .stop_and_wait()
            .await;
        let failure = super::finish_admitted_run(
            &store,
            session_id,
            admission_id,
            turn_id,
            &run_control,
            Ok(successful_run_summary(session_id, turn_id)),
            heartbeat_result,
        )
        .await
        .expect("heartbeat panic must return its durable failed terminal");

        assert!(matches!(
            &failure.terminal().outcome,
            crate::protocol::TurnTerminalOutcome::Failed { error }
                if error.contains("injected heartbeat panic")
        ));
        assert!(matches!(
            run_control.cause(),
            Some(crate::runtime::RunCancellationCause::Failure(message))
                if message.contains("injected heartbeat panic")
        ));
        assert_eq!(
            store
                .session_repo()
                .get_session(session_id)
                .await
                .expect("settled session")
                .status,
            crate::session::SessionStatus::Failed
        );
        assert!(
            store
                .session_repo()
                .admit_session_turn(session_id, crate::protocol::TurnId::new())
                .await
                .expect("readmission")
                .is_some()
        );
    }
}
