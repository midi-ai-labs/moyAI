//! Desktop manages the existing local execution host; installed Runner settings own consent.
use super::{DeviceClient, DeviceNetworkService};
use crate::config::AccessMode;
use crate::runner::{
    LocalRunState, RunnerCommand, RunnerResponse,
    operations::{
        OperationsStore, ReconciliationEvidence, RunnerOperation, RunnerOperationsProjection,
        desktop_consent_matches,
    },
    provision::{DESKTOP_TEMPLATE_ID, ProvisionTemplate},
    shared::{ResourceScope, SharedAttemptProjection, SharedSettings},
};
use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceProject {
    pub id: String,
    pub label: String,
    pub can_control: bool,
    pub can_execute: bool,
    #[serde(default)]
    pub participation_generation: u64,
    pub environment_id: Option<String>,
    #[serde(default)]
    pub directory: Option<Utf8PathBuf>,
    #[serde(default)]
    pub access_mode: Option<AccessMode>,
    pub preparation_state: String,
    pub error: Option<String>,
}
#[derive(Deserialize)]
struct DeviceProjects {
    projects: Vec<DeviceProject>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceExecutionState {
    #[default]
    Unconnected,
    NotSelected,
    NeedsSetup,
    Starting,
    Ready,
    Paused,
    Unavailable,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionReview {
    pub id: String,
    pub directory: Utf8PathBuf,
    pub access_mode: AccessMode,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceExecutionProjection {
    #[cfg(feature = "desktop-e2e")]
    pub isolated_test_host: bool,
    pub revision: String,
    pub state: DeviceExecutionState,
    pub projects: Vec<DeviceProject>,
    pub review: Option<ExecutionReview>,
    pub directory: Option<Utf8PathBuf>,
    pub access_mode: Option<AccessMode>,
    pub accepting: bool,
    #[serde(default)]
    pub folder_change_blocked: bool,
    #[serde(default)]
    pub autostart: bool,
    pub can_pause: bool,
    pub can_resume: bool,
    pub unknown_attempts: Vec<SharedAttemptProjection>,
    pub error: Option<String>,
    #[serde(default)]
    pub reset_review_required: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReceiverAttemptProjection {
    pub attempt_id: String,
    /// Decimal text keeps the exact Runner generation through JavaScript.
    pub generation: String,
    pub job_id: String,
    pub project_id: String,
    pub environment_id: String,
    pub run_id: String,
    pub state: String,
    pub local_state: Option<LocalRunState>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReceiverServiceProjection {
    pub service_id: String,
    pub attempt_id: String,
    /// Decimal text keeps the exact Runner generation through JavaScript.
    pub generation: String,
    /// Opaque identities; the UI reveals titles only from a separately authorized Hub view.
    pub project_id: String,
    pub conversation_id: String,
    pub environment_id: String,
    pub expires_at_ms: Option<u64>,
    pub local_state: String,
    pub uncertain: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReceiverActivityProjection {
    pub runner_id: Option<String>,
    pub attempts: Vec<ReceiverAttemptProjection>,
    pub retained_services: Vec<ReceiverServiceProjection>,
    pub observed_at_ms: Option<u64>,
    /// A failed local observation does not prove that an active attempt stopped.
    pub unavailable: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiverStopTarget {
    pub runner_id: String,
    pub attempt_id: String,
    pub generation: String,
    pub run_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiverServiceStopTarget {
    pub runner_id: String,
    pub service_id: String,
    pub attempt_id: String,
    pub generation: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DeviceExecutionCommand {
    Prepare {
        access_mode: AccessMode,
    },
    Enable {
        review_id: String,
        #[serde(default)]
        previous_execution_confirmed: bool,
    },
    Pause,
    Resume,
    InstallAutostart,
    RemoveAutostart,
    Reconcile {
        attempt_id: String,
        generation: u64,
        reason: String,
        evidence: ReconciliationEvidence,
    },
}
#[derive(Default)]
pub(super) struct ExecutionOwner {
    pub(super) started: AtomicBool,
    /// This process paused intake for an update; its own marker must not be resumed here.
    update_pause_owned: AtomicBool,
    pub(super) lane: std::sync::Arc<tokio::sync::Mutex<()>>,
    state: Mutex<ExecutionRuntime>,
    receiver: Mutex<ReceiverActivityProjection>,
}
#[derive(Default)]
struct ExecutionRuntime {
    revision: u64,
    binding: String,
    view: DeviceExecutionProjection,
}
impl ExecutionRuntime {
    fn revise(&mut self, mut view: DeviceExecutionProjection) {
        view.revision = self.view.revision.clone();
        if self.view != view {
            self.revision += 1;
            view.revision = self.revision.to_string();
            self.view = view;
        }
    }
    fn bind(&mut self, binding: &str) {
        if self.binding != binding {
            self.binding = binding.into();
            self.revise(DeviceExecutionProjection::default());
        }
    }
    fn refresh_projects(&mut self, mut projects: Vec<DeviceProject>, consented: bool) {
        let mut view = self.view.clone();
        // Local filesystem authority comes only from the installed Runner, never Hub JSON.
        for project in &mut projects {
            let previous = self.view.projects.iter().find(|old| {
                consented
                    && project.can_execute
                    && old.id == project.id
                    && old.environment_id == project.environment_id
            });
            project.directory = previous.and_then(|old| old.directory.clone());
            project.access_mode = previous.and_then(|old| old.access_mode);
        }
        view.projects = projects;
        if !consented {
            view.accepting = false;
            view.autostart = false;
            view.can_pause = false;
            view.can_resume = false;
            view.unknown_attempts.clear();
            // A project poll cannot confirm that the pending native setup succeeded.
            // Keep its failure visible alongside the review until retry or replacement.
            if view.review.is_none() {
                view.error = None;
            }
            view.directory = None;
            view.access_mode = None;
            view.state = if view.error.is_some() {
                DeviceExecutionState::Unavailable
            } else if view.projects.iter().any(|project| project.can_execute) {
                DeviceExecutionState::NeedsSetup
            } else {
                DeviceExecutionState::NotSelected
            };
        } else if matches!(
            view.state,
            DeviceExecutionState::Unconnected | DeviceExecutionState::NeedsSetup
        ) {
            view.state = DeviceExecutionState::Starting;
        }
        self.revise(view);
    }
}
struct Connection {
    client: DeviceClient,
    hub_id: String,
    binding: String,
}

impl DeviceNetworkService {
    fn saved_execution_binding(&self) -> Result<String, super::DeviceError> {
        let binding = {
            let state = self
                .inner
                .state
                .lock()
                .map_err(|_| super::DeviceError::Unavailable)?;
            format!(
                "{}|{}|{}|{:x}",
                state
                    .settings
                    .hub_id
                    .as_deref()
                    .ok_or(super::DeviceError::InvalidIdentity)?,
                state
                    .settings
                    .device_id
                    .as_deref()
                    .ok_or(super::DeviceError::InvalidIdentity)?,
                state.shared.validate()?.as_str().trim_end_matches('/'),
                Sha256::digest(state.shared.ca_certificate_pem.as_bytes())
            )
        };
        Ok(binding)
    }

    // Called under the execution and device lanes. Use the Runner's durable
    // Pause, never the update pause which would resume on the next launch.
    pub(super) async fn pause_for_rejoin(&self, adopting: bool) -> Result<(), super::DeviceError> {
        use super::DeviceError::{EndpointChangeBusy, EndpointChangeRunnerUnconfirmed, Storage};
        let installed = OperationsStore::open(&self.inner.store.paths().data_dir)
            .map_err(|_| Storage)?
            .installed;
        if installed.settings.is_none() {
            return Ok(());
        }
        let binding = self.saved_execution_binding()?;
        let matches = |saved: Option<&str>| {
            saved.is_some_and(|value| desktop_consent_matches(value, &binding))
        };
        if !matches(installed.desktop_binding.as_deref()) {
            return Err(EndpointChangeBusy);
        }
        let status = ensure_status()
            .await
            .map_err(|_| EndpointChangeRunnerUnconfirmed)?;
        if status.mode != "shared" || !matches(status.desktop_binding.as_deref()) {
            return Err(EndpointChangeRunnerUnconfirmed);
        }
        remove_update_pause_marker(&self.inner.directory).map_err(|_| Storage)?;
        let paused = request_operation(status.runner_id, RunnerOperation::Pause)
            .await
            .map_err(|_| EndpointChangeRunnerUnconfirmed)?;
        if paused.accepting
            || paused.state != "paused"
            || !matches(paused.desktop_binding.as_deref())
        {
            return Err(EndpointChangeRunnerUnconfirmed);
        }
        if adopting {
            // The old worker holds the expired TLS client. Retire it only
            // at its normal idle boundary, before the new leaf is saved.
            self.quiesce_endpoint_change().await?;
        }
        Ok(())
    }

    pub(super) async fn quiesce_endpoint_change(&self) -> Result<(), super::DeviceError> {
        let installed = OperationsStore::open(&self.inner.store.paths().data_dir)
            .map_err(|_| super::DeviceError::Storage)?
            .installed;
        if installed.settings.is_none() {
            return Ok(());
        }
        let binding = self.saved_execution_binding()?;
        if !installed
            .desktop_binding
            .as_deref()
            .is_some_and(|saved| desktop_consent_matches(saved, &binding))
            || matches!(
                installed.mode,
                crate::runner::operations::ProvisionMode::Available
            )
            || installed.maintenance_until_ms.is_some()
        {
            return Err(super::DeviceError::EndpointChangeBusy);
        }
        tokio::task::spawn_blocking(move || {
            #[cfg(windows)]
            {
                crate::runner::windows::quiesce_desktop_for_endpoint_change(&binding)
                    .map_err(|_| super::DeviceError::EndpointChangeRunnerUnconfirmed)
            }
            #[cfg(not(windows))]
            {
                let _ = binding;
                Err(super::DeviceError::EndpointChangeRunnerUnconfirmed)
            }
        })
        .await
        .map_err(|_| super::DeviceError::EndpointChangeRunnerUnconfirmed)?
    }

    /// Desktop calls this once. Runner transport never recursively manages another Runner.
    pub fn start_execution_management(&self) {
        if self.inner.execution.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = self.downgrade();
        tokio::spawn(async move {
            loop {
                let Some(service) = weak.upgrade() else {
                    break;
                };
                if service.inner.state.lock().unwrap().closing {
                    break;
                }
                if let Ok(_lane) = service.inner.execution.lane.try_lock() {
                    service.refresh_receiver_activity().await;
                    if let Err(error) = service.refresh_execution().await {
                        service.execution_error(error);
                    }
                }
                drop(service);
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
        });
    }
    /// Stop new shared work before an update while current attempts finish.
    /// The marker records that this pause was not the user's own, so the next
    /// Desktop process can restore intake after the update.
    pub async fn pause_execution_for_update(&self) -> Result<bool, String> {
        let projection = self.execution_projection();
        if !projection.can_pause {
            return Ok(false);
        }
        self.inner
            .execution
            .update_pause_owned
            .store(true, Ordering::Release);
        // Write the marker first: a crash after Pause must not leave an unexplained pause.
        if write_update_pause_marker(&self.inner.directory).is_err() {
            self.inner
                .execution
                .update_pause_owned
                .store(false, Ordering::Release);
            return Err("更新の準備の記録を保存できません。受付は変更していません。".into());
        }
        let result = self
            .execution_command(&projection.revision, DeviceExecutionCommand::Pause)
            .await;
        if let Some(error) = result.error {
            let _ = remove_update_pause_marker(&self.inner.directory);
            self.inner
                .execution
                .update_pause_owned
                .store(false, Ordering::Release);
            return Err(error);
        }
        Ok(true)
    }

    /// Resume intake only when the update preparation paused it. A pause the
    /// user made, or one this process still owns, is left unchanged.
    pub async fn resume_execution_paused_for_update(&self) -> Result<bool, String> {
        if !update_pause_marker_exists(&self.inner.directory) {
            return Ok(false);
        }
        let projection = self.execution_projection();
        if projection.can_pause {
            // Intake is already open (for example, the user resumed it).
            remove_update_pause_marker(&self.inner.directory)
                .map_err(|_| "更新の準備の記録を削除できません。".to_string())?;
            self.inner
                .execution
                .update_pause_owned
                .store(false, Ordering::Release);
            return Ok(false);
        }
        if !projection.can_resume {
            return Ok(false);
        }
        let result = self
            .execution_command(&projection.revision, DeviceExecutionCommand::Resume)
            .await;
        if let Some(error) = result.error {
            return Err(error);
        }
        remove_update_pause_marker(&self.inner.directory)
            .map_err(|_| "更新の準備の記録を削除できません。".to_string())?;
        self.inner
            .execution
            .update_pause_owned
            .store(false, Ordering::Release);
        Ok(true)
    }

    /// True while a previous process left intake paused for an update.
    pub fn startup_resume_after_update_pending(&self) -> bool {
        !self
            .inner
            .execution
            .update_pause_owned
            .load(Ordering::Acquire)
            && update_pause_marker_exists(&self.inner.directory)
    }

    pub fn execution_projection(&self) -> DeviceExecutionProjection {
        let mut value = self.inner.execution.state.lock().unwrap().view.clone();
        value.reset_review_required = super::reset::ResetState::load(&self.inner.directory)
            .map_or(true, |reset| reset.execution_review_required);
        #[cfg(feature = "desktop-e2e")]
        {
            value.isolated_test_host = std::env::var_os("MOYAI_DESKTOP_E2E_RUNNER").is_some()
                && std::env::var_os("MOYAI_TEST_RESOURCE_REGISTRY").is_some();
        }
        if value.revision.is_empty() {
            value.revision = "0".into();
        }
        value
    }
    #[cfg(test)]
    pub(crate) fn set_execution_projects_for_test(&self, projects: Vec<DeviceProject>) {
        let mut state = self.inner.execution.state.lock().unwrap();
        let mut view = state.view.clone();
        view.projects = projects;
        state.revise(view);
    }

    pub fn receiver_activity_projection(&self) -> ReceiverActivityProjection {
        self.inner.execution.receiver.lock().unwrap().clone()
    }

    pub async fn stop_receiver_attempt(
        &self,
        target: ReceiverStopTarget,
    ) -> Result<ReceiverActivityProjection, String> {
        let current = self.receiver_activity_projection();
        if current.unavailable
            || current.runner_id.as_deref() != Some(&target.runner_id)
            || !current.attempts.iter().any(|attempt| {
                attempt.attempt_id == target.attempt_id
                    && attempt.generation == target.generation
                    && attempt.run_id == target.run_id
                    && attempt.state == "executing"
                    && !matches!(
                        attempt.local_state,
                        Some(
                            LocalRunState::Stopping
                                | LocalRunState::Draining
                                | LocalRunState::Settled
                        )
                    )
            })
        {
            return Err("停止対象の実行が変わりました。現在の状態を確認してください。".into());
        }
        let runner_id = target
            .runner_id
            .parse::<ulid::Ulid>()
            .map_err(|_| "実行機能の識別子が不正です。".to_string())?;
        let run_id = target
            .run_id
            .parse::<ulid::Ulid>()
            .map_err(|_| "停止対象の識別子が不正です。".to_string())?;
        let generation = target
            .generation
            .parse::<u64>()
            .map_err(|_| "停止対象の世代が不正です。".to_string())?;
        let attempt_id = target.attempt_id;
        tokio::task::spawn_blocking(move || {
            #[cfg(windows)]
            {
                match crate::runner::windows::request(&RunnerCommand::Operations {
                    runner_id,
                    operation: RunnerOperation::StopShared {
                        attempt_id,
                        generation,
                        run_id,
                    },
                })
                .map_err(|error| error.message)?
                {
                    RunnerResponse::Operations { .. } => Ok::<(), String>(()),
                    _ => Err("実行機能からの応答が不正です。".into()),
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (runner_id, run_id, generation, attempt_id);
                Err("実行機能はWindowsで使用してください。".into())
            }
        })
        .await
        .map_err(|_| "実行機能との通信を確認できません。".to_string())??;
        self.refresh_receiver_activity().await;
        Ok(self.receiver_activity_projection())
    }

    pub async fn stop_receiver_service(
        &self,
        target: ReceiverServiceStopTarget,
    ) -> Result<ReceiverActivityProjection, String> {
        let current = self.receiver_activity_projection();
        if current.unavailable
            || current.runner_id.as_deref() != Some(&target.runner_id)
            || !current.retained_services.iter().any(|service| {
                service.service_id == target.service_id
                    && service.attempt_id == target.attempt_id
                    && service.generation == target.generation
                    && service.local_state == "running"
                    && !service.uncertain
            })
        {
            return Err("停止対象のアプリが変わりました。現在の状態を確認してください。".into());
        }
        let runner_id = target
            .runner_id
            .parse::<ulid::Ulid>()
            .map_err(|_| "実行機能の識別子が不正です。".to_string())?;
        let generation = target
            .generation
            .parse::<u64>()
            .map_err(|_| "停止対象の世代が不正です。".to_string())?;
        tokio::task::spawn_blocking(move || {
            #[cfg(windows)]
            {
                match crate::runner::windows::request(&RunnerCommand::Operations {
                    runner_id,
                    operation: RunnerOperation::StopRetainedService {
                        service_id: target.service_id,
                        attempt_id: target.attempt_id,
                        generation,
                    },
                })
                .map_err(|error| error.message)?
                {
                    RunnerResponse::Operations { .. } => Ok::<(), String>(()),
                    _ => Err("実行機能からの応答が不正です。".into()),
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (runner_id, generation, target);
                Err("実行機能はWindowsで使用してください。".into())
            }
        })
        .await
        .map_err(|_| "実行機能との通信を確認できません。".to_string())??;
        self.refresh_receiver_activity().await;
        Ok(self.receiver_activity_projection())
    }

    async fn refresh_receiver_activity(&self) {
        let result = tokio::task::spawn_blocking(read_local_receiver).await;
        let mut current = self.inner.execution.receiver.lock().unwrap();
        match result {
            Ok(Ok((runner_id, Some(status)))) => {
                *current = ReceiverActivityProjection {
                    runner_id: Some(runner_id.to_string()),
                    attempts: status
                        .attempts
                        .into_iter()
                        .map(|attempt| ReceiverAttemptProjection {
                            attempt_id: attempt.attempt_id,
                            generation: attempt.generation.to_string(),
                            job_id: attempt.job_id,
                            project_id: attempt.project_id,
                            environment_id: attempt.environment_id,
                            run_id: attempt.run_id.to_string(),
                            state: attempt.state,
                            local_state: attempt.local_state,
                        })
                        .collect(),
                    retained_services: status
                        .retained_services
                        .into_iter()
                        .map(|service| ReceiverServiceProjection {
                            service_id: service.service_id,
                            attempt_id: service.attempt_id,
                            generation: service.generation.to_string(),
                            project_id: service.project_id,
                            conversation_id: service.conversation_id,
                            environment_id: service.environment_id,
                            expires_at_ms: service.expires_at_ms,
                            local_state: service.local_state,
                            uncertain: service.uncertain,
                        })
                        .collect(),
                    observed_at_ms: Some(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as u64,
                    ),
                    unavailable: false,
                };
            }
            Ok(Ok((_runner_id, None)))
                if current.attempts.is_empty() && current.retained_services.is_empty() =>
            {
                *current = ReceiverActivityProjection::default()
            }
            _ => current.unavailable = true,
        }
    }
    fn execution_error(&self, message: String) {
        let mut state = self.inner.execution.state.lock().unwrap();
        let mut view = state.view.clone();
        view.state = DeviceExecutionState::Unavailable;
        view.accepting = false;
        view.can_pause = false;
        view.can_resume = false;
        view.error = Some(message);
        state.revise(view);
    }
    fn execution_connection(&self) -> Option<Connection> {
        let state = self.inner.state.lock().ok()?;
        if state.closing || state.status != "active" {
            return None;
        }
        let hub_id = state.settings.hub_id.clone()?;
        let client = state.client.clone()?;
        let binding = format!(
            "{}|{}|{}|{:x}",
            hub_id,
            client.device_id,
            client.endpoint(),
            Sha256::digest(state.shared.ca_certificate_pem.as_bytes())
        );
        Some(Connection {
            client,
            hub_id,
            binding,
        })
    }
    fn require_execution_binding(&self, binding: &str) -> Result<(), String> {
        if self
            .execution_connection()
            .is_none_or(|current| current.binding != binding)
        {
            Err("Hubまたは端末の接続が変わりました。実行場所を選び直してください。".into())
        } else {
            Ok(())
        }
    }
    async fn refresh_execution(&self) -> Result<(), String> {
        let Some(connection) = self.execution_connection() else {
            let mut state = self.inner.execution.state.lock().unwrap();
            state.bind("");
            state.revise(DeviceExecutionProjection::default());
            return Ok(());
        };
        let directory = self.inner.store.paths().data_dir.clone();
        let installed = tokio::task::spawn_blocking(move || {
            OperationsStore::open(&directory).map(|store| store.installed)
        })
        .await
        .map_err(|_| "実行設定を読み込めません。".to_string())?
        .map_err(|e| e.message)?;
        let projects: DeviceProjects = connection
            .client
            .request("/v1/shared/device-projects", None)
            .await
            .map_err(|e| e.to_string())?;
        if projects.projects.len() > 1024 {
            return Err("PCのプロジェクト設定が上限を超えています。".into());
        }
        self.require_execution_binding(&connection.binding)?;
        {
            let mut state = self.inner.execution.state.lock().unwrap();
            state.bind(&connection.binding);
            let consented = installed
                .desktop_binding
                .as_deref()
                .is_some_and(|saved| desktop_consent_matches(saved, &connection.binding));
            state.refresh_projects(projects.projects, consented);
            if !consented {
                return Ok(());
            }
        }
        let mut status = ensure_status().await?;
        self.require_execution_binding(&connection.binding)?;
        if !status
            .desktop_binding
            .as_deref()
            .is_some_and(|saved| desktop_consent_matches(saved, &connection.binding))
        {
            return Err("起動中の実行機能と、保存済みのPC設定が一致しません。".into());
        }
        // Consent may already be durable when the first worker startup failed.
        // Retry that same installation only; no accepted execution is replayed.
        if status.mode == "private" {
            let mut settings = installed
                .settings
                .ok_or_else(|| "保存済み実行設定がありません。".to_string())?;
            if !settings.environments.is_empty() {
                return Err("実行機能を再起動して保存済みの環境を復元してください。".into());
            }
            settings.environments.clear();
            let template = installed
                .templates
                .into_iter()
                .find(|value| value.id == DESKTOP_TEMPLATE_ID)
                .ok_or_else(|| "保存済み実行場所がありません。".to_string())?;
            status = request_operation(
                status.runner_id,
                RunnerOperation::InstallDesktop {
                    settings,
                    template,
                    binding: connection.binding.clone(),
                },
            )
            .await?;
            self.require_execution_binding(&connection.binding)?;
        }
        self.accept_execution_status(&connection.binding, status);
        Ok(())
    }
    fn accept_execution_status(&self, binding: &str, status: RunnerOperationsProjection) {
        let mut state = self.inner.execution.state.lock().unwrap();
        if state.binding != binding {
            return;
        }
        let mut view = state.view.clone();
        for project in &mut view.projects {
            let mapping = project
                .can_execute
                .then_some(())
                .and(project.environment_id.as_deref())
                .and_then(|id| {
                    status
                        .environments
                        .iter()
                        .find(|mapping| mapping.environment_id == id)
                });
            project.directory = mapping.map(|mapping| mapping.directory.clone());
            project.access_mode = mapping.map(|mapping| mapping.access_mode);
        }
        if let Some(template) = status
            .templates
            .iter()
            .find(|value| value.id == DESKTOP_TEMPLATE_ID)
        {
            view.directory = Some(template.base_root.clone());
            view.access_mode = Some(template.access_mode);
        }
        view.accepting = status.accepting;
        view.folder_change_blocked = status.folder_change_blocked;
        view.autostart = status.autostart;
        view.can_pause = status.mode == "shared" && status.state == "available";
        view.can_resume = status.mode == "shared"
            && matches!(status.state.as_str(), "paused" | "draining" | "maintenance");
        view.unknown_attempts = status.unknown_attempts;
        view.error = status.error;
        view.state = if view.error.is_some() {
            DeviceExecutionState::Unavailable
        } else if status.state != "available" {
            DeviceExecutionState::Paused
        } else if !view.projects.iter().any(|project| project.can_execute) {
            DeviceExecutionState::NotSelected
        } else {
            DeviceExecutionState::Ready
        };
        state.revise(view);
    }
    pub(super) async fn bind_project_folder(
        &self,
        project_id: &str,
        environment_id: &str,
        directory: Utf8PathBuf,
        access_mode: AccessMode,
        expected_directory: Option<Utf8PathBuf>,
    ) -> Result<(), String> {
        let _lane = self.inner.execution.lane.lock().await;
        if !super::stable_id(project_id) || !super::stable_id(environment_id) {
            return Err("実行するプロジェクトまたは環境を確認してください。".into());
        }
        let connection = self
            .execution_connection()
            .ok_or_else(|| "このPCのHub接続を確認してください。".to_string())?;
        let current: DeviceProjects = connection
            .client
            .request("/v1/shared/device-projects", None)
            .await
            .map_err(|error| error.to_string())?;
        if !current.projects.iter().any(|project| {
            project.id == project_id
                && project.can_execute
                && project.environment_id.as_deref() == Some(environment_id)
        }) {
            return Err(
                "このPCの実行対象が変わりました。最新のプロジェクト設定を確認してください。".into(),
            );
        }
        self.require_execution_binding(&connection.binding)?;
        let status = ensure_status().await?;
        self.require_execution_binding(&connection.binding)?;
        if !status
            .desktop_binding
            .as_deref()
            .is_some_and(|saved| desktop_consent_matches(saved, &connection.binding))
        {
            return Err("このHubでの実行許可を確認してください。".into());
        }
        let updated = request_operation(
            status.runner_id,
            RunnerOperation::BindProjectFolder {
                project_id: project_id.to_owned(),
                environment_id: environment_id.to_owned(),
                directory,
                access_mode,
                expected_directory,
            },
        )
        .await?;
        self.require_execution_binding(&connection.binding)?;
        self.accept_execution_status(&connection.binding, updated);
        self.refresh_execution().await
    }
    pub async fn execution_command(
        &self,
        expected_revision: &str,
        command: DeviceExecutionCommand,
    ) -> DeviceExecutionProjection {
        let _lane = self.inner.execution.lane.lock().await;
        if self.execution_projection().revision != expected_revision {
            self.execution_error("PCの状態が更新されました。現在の設定を確認してください。".into());
            return self.execution_projection();
        }
        if let Err(error) = self.execute_execution_command(command).await {
            self.execution_error(error);
        }
        self.execution_projection()
    }
    async fn execute_execution_command(
        &self,
        command: DeviceExecutionCommand,
    ) -> Result<(), String> {
        let connection = self
            .execution_connection()
            .ok_or_else(|| "先にこのPCのHub参加を完了してください。".to_string())?;
        match command {
            DeviceExecutionCommand::Prepare { access_mode } => {
                let Some(directory) = choose_execution_root().await? else {
                    return Ok(());
                };
                self.require_execution_binding(&connection.binding)?;
                let mut state = self.inner.execution.state.lock().unwrap();
                state.bind(&connection.binding);
                let mut view = state.view.clone();
                view.review = Some(ExecutionReview {
                    id: ulid::Ulid::new().to_string(),
                    directory,
                    access_mode,
                });
                view.error = None;
                state.revise(view);
            }
            DeviceExecutionCommand::Enable {
                review_id,
                previous_execution_confirmed,
            } => {
                let mut reset = super::reset::ResetState::load(&self.inner.directory)
                    .map_err(|_| "接続リセットの記録を読み込めません。".to_string())?;
                if reset.execution_review_required && !previous_execution_confirmed {
                    return Err("以前の実行が停止していることと、ファイル・外部システムへの影響を確認してから、新しいHubでの実行を許可してください。".into());
                }
                let review = {
                    let state = self.inner.execution.state.lock().unwrap();
                    if state.binding != connection.binding {
                        return Err("PCの接続が変わりました。実行場所を選び直してください。".into());
                    }
                    state
                        .view
                        .review
                        .clone()
                        .filter(|review| review.id == review_id)
                        .ok_or_else(|| {
                            "確認対象の実行設定が変わりました。実行場所を選び直してください。"
                                .to_string()
                        })?
                };
                let status = ensure_status().await?;
                self.require_execution_binding(&connection.binding)?;
                let operation = RunnerOperation::InstallDesktop {
                    settings: SharedSettings {
                        version: 1,
                        hub_id: connection.hub_id,
                        device_id: connection.client.device_id,
                        environments: vec![],
                        resource_scope: ResourceScope::Device,
                    },
                    template: ProvisionTemplate {
                        id: DESKTOP_TEMPLATE_ID.into(),
                        label: "このPCの実行設定".into(),
                        base_root: review.directory,
                        access_mode: review.access_mode,
                        allowed_child_environments: vec![],
                    },
                    binding: connection.binding.clone(),
                };
                let updated = request_operation(status.runner_id, operation).await?;
                self.require_execution_binding(&connection.binding)?;
                reset.execution_review_required = false;
                reset
                    .save(&self.inner.directory)
                    .map_err(|_| "実行前の確認結果を保存できません。".to_string())?;
                self.accept_execution_status(&connection.binding, updated);
                let mut state = self.inner.execution.state.lock().unwrap();
                let mut view = state.view.clone();
                view.review = None;
                state.revise(view);
            }
            DeviceExecutionCommand::Pause
            | DeviceExecutionCommand::Resume
            | DeviceExecutionCommand::InstallAutostart
            | DeviceExecutionCommand::RemoveAutostart
            | DeviceExecutionCommand::Reconcile { .. } => {
                let status = ensure_status().await?;
                self.require_execution_binding(&connection.binding)?;
                if !status
                    .desktop_binding
                    .as_deref()
                    .is_some_and(|saved| desktop_consent_matches(saved, &connection.binding))
                {
                    return Err("現在のHubに対する実行許可を確認できません。".into());
                }
                let operation = match command {
                    DeviceExecutionCommand::Pause => RunnerOperation::Pause,
                    DeviceExecutionCommand::Resume => RunnerOperation::Resume,
                    DeviceExecutionCommand::InstallAutostart => RunnerOperation::InstallAutostart,
                    DeviceExecutionCommand::RemoveAutostart => RunnerOperation::RemoveAutostart,
                    DeviceExecutionCommand::Reconcile {
                        attempt_id,
                        generation,
                        reason,
                        evidence,
                    } => {
                        if !status.unknown_attempts.iter().any(|attempt| {
                            attempt.attempt_id == attempt_id && attempt.generation == generation
                        }) {
                            return Err(
                                "確認対象の実行が変わりました。現在の停止状況を確認してください。"
                                    .into(),
                            );
                        }
                        RunnerOperation::ReconcileUnknown {
                            attempt_id,
                            generation,
                            reason,
                            evidence,
                        }
                    }
                    _ => unreachable!(),
                };
                let status = request_operation(status.runner_id, operation).await?;
                self.require_execution_binding(&connection.binding)?;
                self.accept_execution_status(&connection.binding, status);
            }
        }
        Ok(())
    }
}

const UPDATE_PAUSE_MARKER: &str = "execution-paused-for-update";

fn update_pause_marker_exists(directory: &camino::Utf8Path) -> bool {
    directory.join(UPDATE_PAUSE_MARKER).is_file()
}

fn write_update_pause_marker(directory: &camino::Utf8Path) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)?;
    std::fs::write(directory.join(UPDATE_PAUSE_MARKER), b"")
}

fn remove_update_pause_marker(directory: &camino::Utf8Path) -> std::io::Result<()> {
    match std::fs::remove_file(directory.join(UPDATE_PAUSE_MARKER)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn read_local_receiver()
-> Result<(ulid::Ulid, Option<crate::runner::shared::SharedProjection>), String> {
    #[cfg(windows)]
    {
        let RunnerResponse::Identity { identity } =
            crate::runner::windows::request(&RunnerCommand::Identity)
                .map_err(|error| error.message)?
        else {
            return Err("実行機能からの応答が不正です。".into());
        };
        let RunnerResponse::SharedStatus { status } =
            crate::runner::windows::request(&RunnerCommand::SharedStatus {
                runner_id: identity.runner_id,
            })
            .map_err(|error| error.message)?
        else {
            return Err("実行機能からの応答が不正です。".into());
        };
        Ok((identity.runner_id, status))
    }
    #[cfg(not(windows))]
    {
        Err("実行機能はWindowsで使用してください。".into())
    }
}

async fn ensure_status() -> Result<RunnerOperationsProjection, String> {
    let identity = tokio::task::spawn_blocking(crate::runner::operations::ensure_started)
        .await
        .map_err(|_| "実行機能の起動を確認できません。".to_string())?
        .map_err(|e| e.message)?;
    request_operation(identity.runner_id, RunnerOperation::Status).await
}
async fn request_operation(
    runner_id: ulid::Ulid,
    operation: RunnerOperation,
) -> Result<RunnerOperationsProjection, String> {
    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        let response = crate::runner::windows::request(&RunnerCommand::Operations {
            runner_id,
            operation,
        })
        .map_err(|e| e.message)?;
        #[cfg(not(windows))]
        let response: RunnerResponse = {
            let _ = (runner_id, operation);
            return Err("実行機能はWindowsで使用してください。".into());
        };
        match response {
            RunnerResponse::Operations { projection } => Ok(projection),
            _ => Err("実行機能からの応答が不正です。".into()),
        }
    })
    .await
    .map_err(|_| "実行機能との通信を確認できません。".to_string())?
}
async fn choose_execution_root() -> Result<Option<Utf8PathBuf>, String> {
    #[cfg(feature = "tauri-desktop")]
    {
        tokio::task::spawn_blocking(|| {
            rfd::FileDialog::new()
                .set_title("このPCで仕事を実行する場所")
                .pick_folder()
                .map(Utf8PathBuf::from_path_buf)
                .transpose()
                .map_err(|_| "UTF-8の実行場所を選んでください。".to_string())
        })
        .await
        .map_err(|_| "フォルダを選択できません。".to_string())?
    }
    #[cfg(not(feature = "tauri-desktop"))]
    {
        Err("実行場所はDesktopから選択してください。".into())
    }
}
