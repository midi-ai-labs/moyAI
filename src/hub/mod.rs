//! Desktop Hub catalog, explicit review, and per-turn route ownership.
//!
//! Direct remains the default. Hub permits and gateway targets live only in memory;
//! prompt and response traffic uses a separate local gateway process.

mod catalog_review;
mod client;
mod connection;
mod settings;
pub use catalog_review::{
    HubCatalogBaseline, HubCatalogComparison, HubCatalogComparisonStatus, HubCatalogModelChange,
};
pub use client::HubCatalogClient;
pub(crate) use connection::HubExecutionGuard;
pub use connection::{
    HubConnection, HubConnectionProjection, HubConnectionStatus, HubReviewContext,
};
pub use connection::{HubRouteMode, HubTurnRoute};
pub use settings::{HubSettings, HubSettingsStore};

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

const MAX_MODELS: usize = 128;
const MAX_SELECTED_MODELS: usize = 128;
const MAX_CAPABILITIES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HubRequestPurpose {
    UserTurn,
    Preparation,
    Delegated,
}

/// Decimal wire representation avoids loss of revision identity in JavaScript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CatalogRevision(u64);

impl CatalogRevision {
    pub fn new(value: u64) -> Result<Self, HubError> {
        if value == 0 {
            return Err(HubError::InvalidCatalog);
        }
        Ok(Self(value))
    }
}

impl Serialize for CatalogRevision {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for CatalogRevision {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let value = raw.parse::<u64>().map_err(serde::de::Error::custom)?;
        if value == 0 || value.to_string() != raw {
            return Err(serde::de::Error::custom(
                "expected positive canonical decimal revision",
            ));
        }
        Ok(Self(value))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubModel {
    pub id: String,
    pub label: String,
    pub capabilities: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system_prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogChange {
    pub revision: CatalogRevision,
    pub at_ms: u64,
    pub summary: String,
}

/// Observed host allocations, separate from the reviewed model definitions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubContextWindow {
    pub minimum: Option<u32>,
    pub has_unknown: bool,
}

impl HubConnectionProjection {
    /// Until the first request reports actual usage, show the limit the selected
    /// Main route would use, including a session-specific numeric override.
    pub(crate) fn main_context_limit(&self, config: &crate::config::ResolvedConfig) -> u32 {
        let mut value = config.model.context_window;
        if self.main_mode == HubRouteMode::Hub {
            let capacity = self
                .main_review
                .as_ref()
                .zip(self.catalog.as_ref())
                .and_then(|(review, catalog)| review.selection.context_window(catalog).limit());
            let mut source = config.model.window_source;
            source.resolve(&mut value, capacity);
        }
        value
    }
}

impl HubContextWindow {
    pub(crate) fn limit(self) -> Option<u32> {
        let minimum = self.minimum?;
        Some(if self.has_unknown {
            minimum.min(crate::config::DEFAULT_MODEL_CONTEXT_WINDOW)
        } else {
            minimum
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubCatalog {
    pub hub_id: String,
    pub software_version: String,
    pub revision: CatalogRevision,
    pub models: Vec<HubModel>,
    pub changes: Vec<CatalogChange>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub context_windows: std::collections::BTreeMap<String, HubContextWindow>,
    #[serde(default)]
    pub team_default_model_id: Option<String>,
    #[serde(default)]
    pub team_default_side_model_id: Option<String>,
    #[serde(default)]
    pub team_default_approve_model_id: Option<String>,
    #[serde(default)]
    pub default_selections: HubDefaultSelections,
}

impl HubCatalog {
    pub fn validate(&self) -> Result<(), HubError> {
        if !valid_id(&self.hub_id)
            || !bounded_text(&self.software_version, 128)
            || self.models.len() > MAX_MODELS
            || self.changes.len() > 64
        {
            return Err(HubError::InvalidCatalog);
        }
        let mut ids = BTreeSet::new();
        for model in &self.models {
            if !valid_id(&model.id)
                || !bounded_text(&model.label, 256)
                || !ids.insert(&model.id)
                || model.capabilities.len() > MAX_CAPABILITIES
                || model.system_prompt.chars().count()
                    > crate::system_prompt::MAX_USER_CONFIGURED_SYSTEM_PROMPT_CHARS
                || model.system_prompt.trim() != model.system_prompt
                || model
                    .capabilities
                    .iter()
                    .any(|capability| !valid_capability(capability))
            {
                return Err(HubError::InvalidCatalog);
            }
        }
        for id in [
            &self.team_default_model_id,
            &self.team_default_side_model_id,
            &self.team_default_approve_model_id,
        ]
        .into_iter()
        .flatten()
        {
            if !ids.contains(id) {
                return Err(HubError::InvalidCatalog);
            }
        }
        if self.context_windows.keys().any(|k| !ids.contains(k)) {
            return Err(HubError::InvalidCatalog);
        }
        self.default_selections.validate_shape()?;
        let mut previous = None;
        for change in &self.changes {
            if change.revision > self.revision
                || previous.is_some_and(|revision| revision >= change.revision)
                || !bounded_text(&change.summary, 2048)
            {
                return Err(HubError::InvalidCatalog);
            }
            previous = Some(change.revision);
        }
        Ok(())
    }

    /// UI review data; comparing catalogs never marks a revision reviewed.
    pub fn diff(&self, previous: &Self) -> Result<CatalogDiff, HubError> {
        self.validate()?;
        previous.validate()?;
        if self.hub_id != previous.hub_id {
            return Err(HubError::DifferentHub);
        }
        if self.revision < previous.revision {
            return Err(HubError::RevisionRollback);
        }
        if self.revision == previous.revision && self != previous {
            // A reload can change the allocation without changing any reviewed fact.
            let mut expected = previous.clone();
            expected.context_windows.clone_from(&self.context_windows);
            if self != &expected {
                return Err(HubError::InvalidCatalog);
            }
        }
        let mut diff = CatalogDiff {
            software_changed: self.software_version != previous.software_version,
            ..CatalogDiff::default()
        };
        for model in &self.models {
            match previous.models.iter().find(|old| old.id == model.id) {
                None => diff.added.push(model.id.clone()),
                Some(old) if old != model => diff.changed.push(model.id.clone()),
                Some(_) => {}
            }
        }
        diff.removed.extend(
            previous
                .models
                .iter()
                .filter(|old| !self.models.iter().any(|model| model.id == old.id))
                .map(|old| old.id.clone()),
        );
        Ok(diff)
    }
}

/// Role recommendations are derived from the Hub catalog, never a second saved selection.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubDefaultSelections {
    pub main: Option<HubSelection>,
    pub side_chat: Option<HubSelection>,
    pub approve: Option<HubSelection>,
}

impl HubDefaultSelections {
    fn validate_shape(&self) -> Result<(), HubError> {
        for selection in [&self.main, &self.side_chat, &self.approve]
            .into_iter()
            .flatten()
        {
            selection.validate_shape()?;
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
    pub software_changed: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubWaitPolicy {
    #[default]
    WaitForPreferred,
    AllowSelectedFallback,
}

/// Durable preferences contain logical identities only, never allocated endpoints or permits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubSelection {
    pub allowed_model_ids: BTreeSet<String>,
    pub preferred_model_id: String,
    pub required_capabilities: BTreeSet<String>,
    pub wait_policy: HubWaitPolicy,
    pub affinity_turns: u16,
}

impl HubSelection {
    pub(crate) fn context_window(&self, catalog: &HubCatalog) -> HubContextWindow {
        let mut result = HubContextWindow::default();
        for model in self.selectable_models(catalog) {
            let window = catalog.context_windows.get(&model.id);
            if let Some(n) = window.and_then(|w| w.minimum).filter(|n| *n > 0) {
                result.minimum = Some(result.minimum.map_or(n, |min| min.min(n)));
            } else {
                result.has_unknown = true;
            }
            result.has_unknown |= window.is_some_and(|w| w.has_unknown);
        }
        result
    }

    pub(super) fn selectable_models<'a>(
        &'a self,
        catalog: &'a HubCatalog,
    ) -> impl Iterator<Item = &'a HubModel> {
        catalog.models.iter().filter(|model| {
            self.allowed_model_ids.contains(&model.id)
                && self.required_capabilities.is_subset(&model.capabilities)
                && (self.wait_policy == HubWaitPolicy::AllowSelectedFallback
                    || model.id == self.preferred_model_id)
        })
    }

    pub fn validate_shape(&self) -> Result<(), HubError> {
        if self.allowed_model_ids.is_empty()
            || self.allowed_model_ids.len() > MAX_SELECTED_MODELS
            || self.allowed_model_ids.iter().any(|id| !valid_id(id))
            || !self.allowed_model_ids.contains(&self.preferred_model_id)
            || !(1..=100).contains(&self.affinity_turns)
            || self.required_capabilities.len() > MAX_CAPABILITIES
            || self
                .required_capabilities
                .iter()
                .any(|capability| !valid_capability(capability))
        {
            return Err(HubError::InvalidSelection);
        }
        Ok(())
    }

    pub fn validate(&self, catalog: &HubCatalog) -> Result<(), HubError> {
        catalog.validate()?;
        self.validate_shape()?;
        let mut compatible = false;
        for id in &self.allowed_model_ids {
            let model = catalog
                .models
                .iter()
                .find(|model| &model.id == id)
                .ok_or(HubError::ModelRemoved)?;
            if self.required_capabilities.is_subset(&model.capabilities) {
                compatible = true;
            }
        }
        if !compatible {
            return Err(HubError::CapabilityMismatch);
        }
        if self.wait_policy == HubWaitPolicy::WaitForPreferred
            && catalog
                .models
                .iter()
                .find(|model| model.id == self.preferred_model_id)
                .is_none_or(|model| !self.required_capabilities.is_subset(&model.capabilities))
        {
            return Err(HubError::CapabilityMismatch);
        }
        Ok(())
    }
}

/// Candidate produced by an explicit review action. The caller must atomically persist it with
/// the settings target before publishing it as effective configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedHubSelection {
    pub hub_id: String,
    pub reviewed_revision: CatalogRevision,
    pub selection: HubSelection,
}

impl ReviewedHubSelection {
    pub fn review(
        catalog: &HubCatalog,
        expected_hub_id: &str,
        expected_revision: CatalogRevision,
        selection: HubSelection,
    ) -> Result<Self, HubError> {
        if catalog.hub_id != expected_hub_id {
            return Err(HubError::DifferentHub);
        }
        if catalog.revision != expected_revision {
            return Err(HubError::ReviewRequired);
        }
        selection.validate(catalog)?;
        Ok(Self {
            hub_id: catalog.hub_id.clone(),
            reviewed_revision: catalog.revision,
            selection,
        })
    }

    /// Gate every Hub-managed turn/request before allocation. No provider fallback is returned.
    pub fn check_admission(&self, catalog: &HubCatalog) -> Result<(), HubError> {
        catalog.validate()?;
        if catalog.hub_id != self.hub_id {
            return Err(HubError::DifferentHub);
        }
        if catalog.revision < self.reviewed_revision {
            return Err(HubError::RevisionRollback);
        }
        if catalog.revision != self.reviewed_revision {
            return Err(HubError::ReviewRequired);
        }
        self.selection.validate(catalog)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelRoute {
    #[default]
    Direct,
    Hub {
        reviewed: ReviewedHubSelection,
    },
}

impl ModelRoute {
    pub fn check_admission(&self, catalog: Option<&HubCatalog>) -> Result<(), HubError> {
        match self {
            Self::Direct => Ok(()),
            Self::Hub { reviewed } => {
                reviewed.check_admission(catalog.ok_or(HubError::Unavailable)?)
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesktopHubRoutes {
    pub main: ModelRoute,
    pub side_chat: ModelRoute,
    pub approve: ModelRoute,
}

/// Safe public errors intentionally omit URL, response body and credential material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum HubError {
    #[error("このモデルのシステムプロンプトには、対応するDesktopとRunnerへの更新が必要です。")]
    ModelSystemPromptUnsupported,
    #[error("このHubは子エージェントの独立実行に未対応です。Hubを更新してください。")]
    DelegatedExecutionUnsupported,
    #[error("A Hub turn is already active for this context")]
    RouteBusy,
    #[error("Hub request routing is unavailable")]
    GatewayUnavailable,
    #[error("The Hub route lease expired; reconnect and start a new turn")]
    LeaseExpired,
    #[error("The Hub request permit expired; start a new turn")]
    PermitExpired,
    #[error("The Hub turn was already completed or cancelled; start a new turn")]
    TurnClosed,
    #[error("The Hub connection heartbeat expired; reconnect before continuing")]
    StaleClient,
    #[error("Hub connection changed; reload the current connection")]
    ConnectionChanged,
    #[error("Hub settings changed; reload before saving")]
    SettingsChanged,
    #[error("Hub settings are invalid; the existing file was preserved")]
    SettingsInvalid,
    #[error("Hub settings storage is unavailable")]
    SettingsUnavailable,
    #[error("Hub settings are being saved by another process")]
    SettingsBusy,
    #[error("Hub connection settings are invalid")]
    InvalidConnection,
    #[error("Hub authentication failed")]
    Unauthorized,
    #[error("Hub did not respond within the configured deadline")]
    Deadline,
    #[error("Hub is unavailable; the selected route has not been changed")]
    Unavailable,
    #[error("Hub redirects are not permitted")]
    Redirect,
    #[error("Hub catalog exceeded the response limit")]
    ResponseLimit,
    #[error("Hub catalog is invalid or unsupported")]
    InvalidCatalog,
    #[error("The connected Hub identity differs from the reviewed Hub")]
    DifferentHub,
    #[error("Hub catalog revision moved backwards")]
    RevisionRollback,
    #[error(
        "Hubのモデル設定が変更されたため、次のAIへの要求を停止しました。実行済みの処理は元に戻りません。選んだモデルが引き続き使える場合は、Desktopが新しい設定を自動で確認するので、続きを依頼してください。モデルが削除された場合は、設定でモデルを選び直して保存してください。"
    )]
    ReviewRequired,
    #[error("Choose a nonempty model set, preferred model and valid affinity")]
    InvalidSelection,
    #[error("A selected model no longer exists; update the selection")]
    ModelRemoved,
    #[error("The selected models do not satisfy the required capabilities and wait policy")]
    CapabilityMismatch,
}

impl HubError {
    pub fn code(self) -> &'static str {
        match self {
            Self::ModelSystemPromptUnsupported => "model_system_prompt_unsupported",
            Self::DelegatedExecutionUnsupported => "delegated_execution_unsupported",
            Self::RouteBusy => "route_busy",
            Self::GatewayUnavailable => "gateway_unavailable",
            Self::LeaseExpired => "lease_expired",
            Self::PermitExpired => "permit_expired",
            Self::TurnClosed => "turn_closed",
            Self::StaleClient => "stale_client",
            Self::ConnectionChanged => "connection_changed",
            Self::SettingsChanged => "settings_changed",
            Self::SettingsInvalid => "settings_invalid",
            Self::SettingsUnavailable => "settings_unavailable",
            Self::SettingsBusy => "settings_busy",
            Self::InvalidConnection => "invalid_connection",
            Self::Unauthorized => "unauthorized",
            Self::Deadline => "deadline",
            Self::Unavailable => "unavailable",
            Self::Redirect => "redirect",
            Self::ResponseLimit => "response_limit",
            Self::InvalidCatalog => "invalid_catalog",
            Self::DifferentHub => "different_hub",
            Self::RevisionRollback => "revision_rollback",
            Self::ReviewRequired => "catalog_changed",
            Self::InvalidSelection => "invalid_selection",
            Self::ModelRemoved => "model_removed",
            Self::CapabilityMismatch => "capability_mismatch",
        }
    }
}

pub(super) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_capability(value: &str) -> bool {
    value.len() <= 64 && valid_id(value)
}

fn bounded_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

impl fmt::Display for CatalogRevision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[cfg(test)]
mod tests;
