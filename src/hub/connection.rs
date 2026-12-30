use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::client::{RegisteredHubClient, validated_endpoint};
use super::settings::decimal;
use super::{
    CatalogRevision, HubCatalog, HubCatalogBaseline, HubCatalogClient, HubCatalogComparison,
    HubError, HubSelection, HubSettings, HubSettingsStore, ReviewedHubSelection, bounded_text,
};

#[path = "runtime.rs"]
mod runtime;
pub(crate) use runtime::HubExecutionGuard;
use runtime::{ActiveHubTurn, HubActiveTurnProjection};
pub use runtime::{HubRouteMode, HubTurnRoute};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubReviewContext {
    Main,
    SideChat,
    Approve,
}

impl HubReviewContext {
    const ALL: [Self; 3] = [Self::Main, Self::SideChat, Self::Approve];
    fn index(self) -> usize {
        match self {
            Self::Main => 0,
            Self::SideChat => 1,
            Self::Approve => 2,
        }
    }
    fn review(self, settings: &HubSettings) -> &Option<ReviewedHubSelection> {
        match self {
            Self::Main => &settings.main_review,
            Self::SideChat => &settings.side_chat_review,
            Self::Approve => &settings.approve_review,
        }
    }
    fn baseline(self, settings: &HubSettings) -> Option<&HubCatalogBaseline> {
        match self {
            Self::Main => settings.main_catalog_baseline.as_ref(),
            Self::SideChat => settings.side_chat_catalog_baseline.as_ref(),
            Self::Approve => settings.approve_catalog_baseline.as_ref(),
        }
    }
    fn check_review(self, settings: &HubSettings, catalog: &HubCatalog) -> Result<(), HubError> {
        self.review(settings)
            .as_ref()
            .ok_or(HubError::ReviewRequired)?
            .check_admission(catalog)?;
        // Old settings retain their selection, but cannot prove which catalog was reviewed.
        // An explicit save captures the baseline for this context, never for the other one.
        self.baseline(settings)
            .ok_or(HubError::ReviewRequired)?
            .check_successor(catalog)
    }
    fn uses_default(self, settings: &HubSettings) -> bool {
        match self {
            Self::Main => settings.main_uses_default,
            Self::SideChat => settings.side_chat_uses_default,
            Self::Approve => settings.approve_uses_default,
        }
    }
    /// Hub administrators replace models and update Hub itself, and each change advances the
    /// catalog revision. A saved choice follows a newer revision of the same reviewed catalog
    /// when its models still satisfy it; a Hub-default choice follows the current default.
    /// Rollback, same-revision replacement and a missing baseline keep the explicit review.
    fn carried_review(
        self,
        settings: &HubSettings,
        catalog: &HubCatalog,
        recommendation: Option<&ReviewedHubSelection>,
    ) -> Option<ReviewedHubSelection> {
        let saved = self.review(settings).as_ref()?;
        if catalog.revision <= saved.reviewed_revision {
            return None;
        }
        self.baseline(settings)?.check_successor(catalog).ok()?;
        if self.uses_default(settings)
            && let Some(recommendation) = recommendation
                .filter(|recommendation| recommendation.check_admission(catalog).is_ok())
        {
            return Some(recommendation.clone());
        }
        ReviewedHubSelection::review(
            catalog,
            &saved.hub_id,
            catalog.revision,
            saved.selection.clone(),
        )
        .ok()
    }
    fn set(self, settings: &mut HubSettings, review: ReviewedHubSelection, catalog: &HubCatalog) {
        match self {
            Self::Main => {
                settings.main_review = Some(review);
                settings.main_catalog_baseline = Some(HubCatalogBaseline::capture(catalog));
            }
            Self::SideChat => {
                settings.side_chat_review = Some(review);
                settings.side_chat_catalog_baseline = Some(HubCatalogBaseline::capture(catalog));
            }
            Self::Approve => {
                settings.approve_review = Some(review);
                settings.approve_catalog_baseline = Some(HubCatalogBaseline::capture(catalog));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HubConnectionStatus {
    Disconnected,
    Connecting,
    Connected,
    Stale,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HubReviewConfirmation {
    Unconfirmed,
    Confirmed,
    ReviewRequired,
}

/// Management and active route projection from the same application-owned connection.
#[derive(Debug, Clone, Serialize)]
pub struct HubConnectionProjection {
    pub settings_revision: String,
    pub connection_generation: String,
    pub status: HubConnectionStatus,
    pub endpoint: String,
    pub label: String,
    pub hub_id: Option<String>,
    pub catalog: Option<HubCatalog>,
    pub main_review: Option<ReviewedHubSelection>,
    #[serde(default)]
    pub recommended_main_selection: Option<HubSelection>,
    pub side_chat_review: Option<ReviewedHubSelection>,
    pub approve_review: Option<ReviewedHubSelection>,
    pub recommended_side_chat_selection: Option<HubSelection>,
    pub recommended_approve_selection: Option<HubSelection>,
    pub main_uses_default: bool,
    pub side_chat_uses_default: bool,
    pub approve_uses_default: bool,
    pub main_catalog_comparison: HubCatalogComparison,
    pub side_chat_catalog_comparison: HubCatalogComparison,
    pub approve_catalog_comparison: HubCatalogComparison,
    /// Present after a saved choice followed Hub updates without a user save.
    pub main_auto_update: Option<HubCatalogComparison>,
    pub side_chat_auto_update: Option<HubCatalogComparison>,
    pub approve_auto_update: Option<HubCatalogComparison>,
    pub main_confirmation: HubReviewConfirmation,
    pub side_chat_confirmation: HubReviewConfirmation,
    pub approve_confirmation: HubReviewConfirmation,
    pub error: Option<&'static str>,
    pub main_mode: HubRouteMode,
    pub side_chat_mode: HubRouteMode,
    pub approve_mode: HubRouteMode,
    pub active_main: Option<HubActiveTurnProjection>,
    pub active_side_chat: Option<HubActiveTurnProjection>,
    pub active_approve: Option<HubActiveTurnProjection>,
    pub can_enable_main_hub: bool,
    pub can_enable_side_chat_hub: bool,
    pub can_enable_approve_hub: bool,
    pub can_change_main_mode: bool,
    pub can_change_side_chat_mode: bool,
    pub can_change_approve_mode: bool,
}

/// `fresh` unless the clock moved back to or before `last`; then the next ID after `last`.
fn next_increasing_ulid(last: Option<ulid::Ulid>, fresh: ulid::Ulid) -> ulid::Ulid {
    match last {
        Some(last) if fresh <= last => last.increment().unwrap_or(fresh),
        _ => fresh,
    }
}

struct ConnectionState {
    settings: HubSettings,
    storage_error: Option<HubError>,
    generation: u64,
    status: HubConnectionStatus,
    client: Option<RegisteredHubClient>,
    catalog: Option<HubCatalog>,
    recommendations: [Option<ReviewedHubSelection>; 3],
    // These are remote acknowledgements for the current registration, not extra durable truth.
    confirmed: [Option<ReviewedHubSelection>; 3],
    // The review and baseline before choices followed Hub updates automatically, kept until
    // the user saves that context so the settings screen can show what was adopted.
    followed_from: [Option<(ReviewedHubSelection, HubCatalogBaseline)>; 3],
    cancellation: CancellationToken,
    error: Option<HubError>,
    active: [Option<ActiveHubTurn>; 3],
    /// The latest optional Main turn, and a token cancelled once the Hub has closed it.
    suggestion: Option<(String, CancellationToken)>,
    delegated_active: std::collections::BTreeMap<String, (HubReviewContext, ActiveHubTurn)>,
    /// The Hub rejects a delegated execution at or below the oldest retired one
    /// of this registration, so delegated IDs must keep increasing even when the
    /// PC clock moves back.
    last_delegated_turn_id: Option<ulid::Ulid>,
}

impl ConnectionState {
    fn next_delegated_turn_id(&mut self) -> String {
        let id = next_increasing_ulid(self.last_delegated_turn_id, ulid::Ulid::new());
        self.last_delegated_turn_id = Some(id);
        id.to_string()
    }
    fn approve_active(&self) -> bool {
        self.active[HubReviewContext::Approve.index()].is_some()
            || self
                .delegated_active
                .values()
                .any(|(context, _)| *context == HubReviewContext::Approve)
    }
    fn recommended_selection(&self, context: HubReviewContext) -> Option<HubSelection> {
        self.recommendations[context.index()]
            .as_ref()
            .filter(|review| {
                self.status == HubConnectionStatus::Connected
                    && self
                        .catalog
                        .as_ref()
                        .is_some_and(|catalog| review.check_admission(catalog).is_ok())
            })
            .map(|review| review.selection.clone())
    }
    fn record_review_rejection(
        &mut self,
        context: HubReviewContext,
        revision: CatalogRevision,
        error: HubError,
    ) {
        if context == HubReviewContext::Approve && error == HubError::ReviewRequired {
            self.confirmed[context.index()] = None;
            return;
        }
        if error == HubError::ReviewRequired {
            for confirmed in &mut self.confirmed {
                if confirmed
                    .as_ref()
                    .is_some_and(|value| value.reviewed_revision <= revision)
                {
                    *confirmed = None;
                }
            }
            if self
                .catalog
                .as_ref()
                .is_none_or(|catalog| catalog.revision <= revision)
            {
                self.error = Some(error);
            }
        } else {
            self.error = Some(error);
        }
        if matches!(error, HubError::Unauthorized | HubError::DifferentHub) {
            self.status = HubConnectionStatus::Stale;
            self.confirmed = [None, None, None];
            self.cancellation.cancel();
            HubConnection::revoke(self.client.take());
        }
    }
    fn check_generation(&self, expected: &str) -> Result<(), HubError> {
        if decimal(expected) != Some(self.generation) {
            return Err(HubError::ConnectionChanged);
        }
        Ok(())
    }
    fn check_settings(&self, expected: &str) -> Result<(), HubError> {
        if let Some(error) = self.storage_error {
            return Err(error);
        }
        if expected != self.settings.revision {
            return Err(HubError::SettingsChanged);
        }
        Ok(())
    }
    fn advance(&mut self) -> Result<Option<RegisteredHubClient>, HubError> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(HubError::ConnectionChanged)?;
        self.cancellation.cancel();
        for active in self.active.iter().flatten() {
            active.cancel.cancel();
        }
        for (_, active) in self.delegated_active.values() {
            active.cancel.cancel();
        }
        self.delegated_active.clear();
        self.cancellation = CancellationToken::new();
        self.confirmed = [None, None, None];
        self.error = self.storage_error;
        Ok(self.client.take())
    }
    fn confirmation(&self, context: HubReviewContext) -> HubReviewConfirmation {
        let Some(review) = context.review(&self.settings).as_ref() else {
            return HubReviewConfirmation::Unconfirmed;
        };
        if matches!(
            self.error,
            Some(HubError::ReviewRequired | HubError::DifferentHub)
        ) {
            return HubReviewConfirmation::ReviewRequired;
        }
        if self
            .catalog
            .as_ref()
            .is_some_and(|catalog| context.check_review(&self.settings, catalog).is_err())
        {
            return HubReviewConfirmation::ReviewRequired;
        }
        if self.status == HubConnectionStatus::Connected
            && self.confirmed[context.index()].as_ref() == Some(review)
        {
            HubReviewConfirmation::Confirmed
        } else {
            HubReviewConfirmation::Unconfirmed
        }
    }
    fn auto_update(&self, context: HubReviewContext) -> Option<HubCatalogComparison> {
        self.followed_from[context.index()]
            .as_ref()
            .map(|(review, baseline)| {
                HubCatalogComparison::between(Some(review), Some(baseline), self.catalog.as_ref())
            })
    }
    // Device ownership is sampled before taking the Hub state lock. Both command receipts
    // and polling must describe this same effective connection, not raw legacy mode fields.
    fn projection(&self, managed_endpoint: Option<&str>) -> HubConnectionProjection {
        HubConnectionProjection {
            settings_revision: self.settings.revision.clone(),
            connection_generation: self.generation.to_string(),
            status: self.status,
            endpoint: managed_endpoint
                .unwrap_or(&self.settings.endpoint)
                .to_owned(),
            label: self.settings.label.clone(),
            hub_id: self.settings.hub_id.clone(),
            catalog: self.catalog.clone(),
            main_review: self.settings.main_review.clone(),
            recommended_main_selection: self.recommended_selection(HubReviewContext::Main),
            recommended_side_chat_selection: self.recommended_selection(HubReviewContext::SideChat),
            recommended_approve_selection: self.recommended_selection(HubReviewContext::Approve),
            side_chat_review: self.settings.side_chat_review.clone(),
            approve_review: self.settings.approve_review.clone(),
            main_uses_default: self.settings.main_uses_default,
            side_chat_uses_default: self.settings.side_chat_uses_default,
            approve_uses_default: self.settings.approve_uses_default,
            main_catalog_comparison: HubCatalogComparison::between(
                self.settings.main_review.as_ref(),
                self.settings.main_catalog_baseline.as_ref(),
                self.catalog.as_ref(),
            ),
            side_chat_catalog_comparison: HubCatalogComparison::between(
                self.settings.side_chat_review.as_ref(),
                self.settings.side_chat_catalog_baseline.as_ref(),
                self.catalog.as_ref(),
            ),
            approve_catalog_comparison: HubCatalogComparison::between(
                self.settings.approve_review.as_ref(),
                self.settings.approve_catalog_baseline.as_ref(),
                self.catalog.as_ref(),
            ),
            main_auto_update: self.auto_update(HubReviewContext::Main),
            side_chat_auto_update: self.auto_update(HubReviewContext::SideChat),
            approve_auto_update: self.auto_update(HubReviewContext::Approve),
            main_confirmation: self.confirmation(HubReviewContext::Main),
            side_chat_confirmation: self.confirmation(HubReviewContext::SideChat),
            approve_confirmation: self.confirmation(HubReviewContext::Approve),
            error: self.error.map(HubError::code),
            main_mode: if managed_endpoint.is_some() {
                HubRouteMode::Hub
            } else {
                self.settings.main_mode
            },
            side_chat_mode: if managed_endpoint.is_some() {
                HubRouteMode::Hub
            } else {
                self.settings.side_chat_mode
            },
            approve_mode: if managed_endpoint.is_some() {
                HubRouteMode::Hub
            } else {
                self.settings.approve_mode
            },
            active_main: self.active[0].as_ref().map(|active| active.display.clone()),
            active_side_chat: self.active[1].as_ref().map(|active| active.display.clone()),
            active_approve: self.active[2]
                .as_ref()
                .map(|active| active.display.clone())
                .or_else(|| {
                    self.delegated_active
                        .values()
                        .find(|(context, _)| *context == HubReviewContext::Approve)
                        .map(|(_, active)| active.display.clone())
                }),
            can_enable_main_hub: self.active[0].is_none()
                && self.confirmation(HubReviewContext::Main) == HubReviewConfirmation::Confirmed,
            can_enable_side_chat_hub: self.active[1].is_none()
                && self.confirmation(HubReviewContext::SideChat)
                    == HubReviewConfirmation::Confirmed,
            can_enable_approve_hub: !self.approve_active()
                && self.confirmation(HubReviewContext::Approve) == HubReviewConfirmation::Confirmed,
            can_change_main_mode: managed_endpoint.is_none()
                && self.active[0].is_none()
                && self.storage_error.is_none(),
            can_change_side_chat_mode: managed_endpoint.is_none()
                && self.active[1].is_none()
                && self.storage_error.is_none(),
            can_change_approve_mode: managed_endpoint.is_none()
                && !self.approve_active()
                && self.storage_error.is_none(),
        }
    }
}

struct ConnectionInner {
    state: std::sync::Mutex<ConnectionState>,
    store: Option<HubSettingsStore>,
    network_http: std::sync::Mutex<Option<crate::device_network::ManagedHubHttp>>,
    device_network: std::sync::Mutex<Option<crate::device_network::WeakDeviceNetwork>>,
    // A later save in the same context must not reach Hub before an earlier request completes.
    reviews: [Mutex<()>; 3],
}

impl Drop for ConnectionInner {
    fn drop(&mut self) {
        self.state
            .get_mut()
            .expect("Hub state lock poisoned")
            .cancellation
            .cancel();
    }
}

/// Sole owner for a Desktop's management registration. Startup only loads preferences and
/// never contacts Hub. No credential is retained in settings, Debug, or the web projection.
#[derive(Clone)]
pub struct HubConnection {
    inner: Arc<ConnectionInner>,
}

impl HubConnection {
    fn reviewed_defaults(
        catalog: &HubCatalog,
        defaults: super::HubDefaultSelections,
    ) -> Result<[Option<ReviewedHubSelection>; 3], HubError> {
        let mut result = [None, None, None];
        for (index, selection) in [defaults.main, defaults.side_chat, defaults.approve]
            .into_iter()
            .enumerate()
        {
            result[index] = selection
                .map(|selection| {
                    ReviewedHubSelection::review(
                        catalog,
                        &catalog.hub_id,
                        catalog.revision,
                        selection,
                    )
                })
                .transpose()?;
        }
        Ok(result)
    }
    fn default_review(
        catalog: &HubCatalog,
        selection: Option<HubSelection>,
    ) -> Option<ReviewedHubSelection> {
        ReviewedHubSelection::review(catalog, &catalog.hub_id, catalog.revision, selection?).ok()
    }
    fn check_saved_catalog(settings: &HubSettings, catalog: &HubCatalog) -> Result<(), HubError> {
        if settings
            .hub_id
            .as_ref()
            .is_some_and(|id| id != &catalog.hub_id)
        {
            return Err(HubError::DifferentHub);
        }
        // Approve continuity is checked by its captured review before Guardian dispatch.
        // An unconfirmed Approve choice must not gate ordinary Main/Side startup.
        for context in [HubReviewContext::Main, HubReviewContext::SideChat] {
            if context
                .review(settings)
                .as_ref()
                .is_some_and(|review| review.reviewed_revision > catalog.revision)
            {
                return Err(HubError::RevisionRollback);
            }
            if let Some(baseline) = context.baseline(settings) {
                baseline.check_successor(catalog)?;
            }
        }
        Ok(())
    }

    pub fn new(store: HubSettingsStore) -> Self {
        let (settings, storage_error) = match store.load() {
            Ok(settings) => (settings, None),
            Err(error) => (HubSettings::default(), Some(error)),
        };
        Self {
            inner: Arc::new(ConnectionInner {
                state: std::sync::Mutex::new(ConnectionState {
                    settings,
                    storage_error,
                    generation: 0,
                    status: if storage_error.is_some() {
                        HubConnectionStatus::Error
                    } else {
                        HubConnectionStatus::Disconnected
                    },
                    client: None,
                    catalog: None,
                    recommendations: [None, None, None],
                    confirmed: [None, None, None],
                    followed_from: [None, None, None],
                    cancellation: CancellationToken::new(),
                    error: storage_error,
                    active: [None, None, None],
                    delegated_active: Default::default(),
                    suggestion: None,
                    last_delegated_turn_id: None,
                }),
                store: Some(store),
                network_http: std::sync::Mutex::new(None),
                device_network: std::sync::Mutex::new(None),
                reviews: [Mutex::new(()), Mutex::new(()), Mutex::new(())],
            }),
        }
    }

    pub async fn projection(&self) -> HubConnectionProjection {
        self.projection_now()
    }

    pub(crate) fn attach_device_network(&self, network: crate::device_network::WeakDeviceNetwork) {
        *self.inner.device_network.lock().unwrap() = Some(network);
    }

    /// The device connection is the owner of configured Hub use, including outages and pending
    /// enrollment. Never interpret the absence of a live model session as permission for Direct.
    pub(crate) fn managed_endpoint(&self) -> Option<String> {
        self.inner
            .device_network
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|network| network.upgrade())
            .map(|network| network.projection_now().hub_url)
            .filter(|endpoint| !endpoint.is_empty())
    }

    pub(crate) async fn reset_local(&self) -> Result<HubConnectionProjection, HubError> {
        let managed = self.managed_endpoint();
        let mut state = self.inner.state.lock().unwrap();
        let proposed = HubSettings {
            revision: state.settings.revision.clone(),
            ..HubSettings::default()
        };
        let saved = self.persisted_store()?.save(&proposed)?;
        Self::revoke(state.advance()?);
        state.settings = saved;
        state.storage_error = None;
        state.error = None;
        state.status = HubConnectionStatus::Disconnected;
        state.catalog = None;
        state.recommendations = [None, None, None];
        state.followed_from = [None, None, None];
        *self.inner.network_http.lock().unwrap() = None;
        Ok(state.projection(managed.as_deref()))
    }

    pub(crate) fn has_active_turns(&self) -> bool {
        let state = self.inner.state.lock().expect("Hub state lock poisoned");
        state.active.iter().any(Option::is_some) || !state.delegated_active.is_empty()
    }

    fn persisted_store(&self) -> Result<&HubSettingsStore, HubError> {
        self.inner.store.as_ref().ok_or(HubError::SettingsInvalid)
    }

    /// A remote job captures saved Main and explicit Approve choices in a separate model session and
    /// active-turn owner. Its runtime review never overwrites Desktop preferences.
    pub(crate) async fn device_worker_route(
        endpoint: &str,
        http: crate::device_network::ManagedHubHttp,
        cancel: CancellationToken,
    ) -> Result<HubTurnRoute, HubError> {
        let path = crate::config::loader::global_config_path()
            .map_err(|_| HubError::SettingsUnavailable)?
            .with_file_name("hub-settings.json");
        let settings = HubSettingsStore::new(path).load()?;
        Self::device_worker_route_with_settings(endpoint, http, Some(settings), cancel).await
    }

    /// Each worker captures the same Main selection used by Desktop at admission. A missing
    /// first selection can use the Hub default; a stale or removed saved choice cannot.
    pub(crate) async fn device_worker_route_with_settings(
        endpoint: &str,
        http: crate::device_network::ManagedHubHttp,
        settings: Option<HubSettings>,
        cancel: CancellationToken,
    ) -> Result<HubTurnRoute, HubError> {
        let (client, defaults) =
            super::client::HubCatalogClient::device_session(endpoint, http.clone()).await?;
        let catalog = match client.catalog().await {
            Ok(catalog) => catalog,
            Err(error) => {
                client.disconnect().await;
                return Err(error);
            }
        };
        let review = if let Some(saved) = settings.as_ref() {
            if let Err(error) = Self::check_saved_catalog(&saved, &catalog) {
                Err(error)
            } else if let Some(review) = saved.main_review.as_ref() {
                // Same follow rule as Desktop reconnect; the runtime review is never saved.
                HubReviewContext::Main
                    .check_review(&saved, &catalog)
                    .map(|()| review.clone())
                    .or_else(|error| {
                        let default = Self::default_review(&catalog, defaults.main.clone());
                        HubReviewContext::Main
                            .carried_review(saved, &catalog, default.as_ref())
                            .ok_or(error)
                    })
            } else {
                defaults
                    .main
                    .clone()
                    .ok_or(HubError::CapabilityMismatch)
                    .and_then(|selection| {
                        ReviewedHubSelection::review(
                            &catalog,
                            &catalog.hub_id,
                            catalog.revision,
                            selection,
                        )
                    })
            }
        } else {
            match defaults.main.clone() {
                Some(selection) => ReviewedHubSelection::review(
                    &catalog,
                    &catalog.hub_id,
                    catalog.revision,
                    selection,
                ),
                None => Err(HubError::CapabilityMismatch),
            }
        };
        let review = match review {
            Ok(review) => review,
            Err(error) => {
                client.disconnect().await;
                return Err(error);
            }
        };
        if let Err(error) = client.review(HubReviewContext::Main, &review).await {
            client.disconnect().await;
            return Err(error);
        }
        let mut runtime_settings = HubSettings::default();
        runtime_settings.endpoint = endpoint.to_string();
        runtime_settings.hub_id = Some(catalog.hub_id.clone());
        HubReviewContext::Main.set(&mut runtime_settings, review.clone(), &catalog);
        runtime_settings.main_mode = HubRouteMode::Hub;
        let mut confirmed = [Some(review), None, None];
        // The worker captures the same explicit Approve choice as Desktop. A pending or stale
        // review affects only a later Guardian dispatch, never an ordinary Main turn.
        if let Some(saved) = settings
            .as_ref()
            .filter(|saved| saved.approve_review.is_some())
        {
            runtime_settings.approve_review = saved.approve_review.clone();
            runtime_settings.approve_catalog_baseline = saved.approve_catalog_baseline.clone();
            runtime_settings.approve_mode = HubRouteMode::Hub;
            runtime_settings.approve_uses_default = saved.approve_uses_default;
            let approve = if HubReviewContext::Approve
                .check_review(saved, &catalog)
                .is_ok()
            {
                saved.approve_review.clone()
            } else {
                let default = Self::default_review(&catalog, defaults.approve.clone());
                HubReviewContext::Approve.carried_review(saved, &catalog, default.as_ref())
            };
            if let Some(approve) = approve
                && client
                    .review(HubReviewContext::Approve, &approve)
                    .await
                    .is_ok()
            {
                HubReviewContext::Approve.set(&mut runtime_settings, approve.clone(), &catalog);
                confirmed[2] = Some(approve);
            }
        }
        let cancellation = CancellationToken::new();
        let interval = client.heartbeat_interval_ms;
        let owner = Self {
            inner: Arc::new(ConnectionInner {
                state: std::sync::Mutex::new(ConnectionState {
                    settings: runtime_settings,
                    storage_error: None,
                    generation: 0,
                    status: HubConnectionStatus::Connected,
                    client: Some(client),
                    catalog: Some(catalog),
                    recommendations: [None, None, None],
                    confirmed,
                    followed_from: [None, None, None],
                    cancellation: cancellation.clone(),
                    error: None,
                    active: [None, None, None],
                    delegated_active: Default::default(),
                    suggestion: None,
                    last_delegated_turn_id: None,
                }),
                store: None,
                network_http: std::sync::Mutex::new(Some(http)),
                device_network: std::sync::Mutex::new(None),
                reviews: [Mutex::new(()), Mutex::new(()), Mutex::new(())],
            }),
        };
        let route = owner
            .begin_turn(HubReviewContext::Main, cancel)?
            .ok_or(HubError::Unavailable)?;
        owner.start_heartbeat(0, interval, cancellation);
        Ok(route)
    }

    /// Adopt the authenticated device model session without exposing its credentials.
    /// Existing model reviews survive; each unconfigured role adopts its available Hub default.
    pub(crate) async fn connect_device(
        &self,
        endpoint: &str,
        http: crate::device_network::ManagedHubHttp,
        _use_default: bool,
        expected_connection_generation: Option<&str>,
    ) -> Result<HubConnectionProjection, HubError> {
        let endpoint = validated_endpoint(endpoint)?.to_string();
        let generation = {
            let mut state = self.inner.state.lock().unwrap();
            if let Some(expected) = expected_connection_generation {
                state.check_generation(expected)?;
            }
            if state.active.iter().any(Option::is_some) || !state.delegated_active.is_empty() {
                return Err(HubError::RouteBusy);
            }
            Self::revoke(state.advance()?);
            state.status = HubConnectionStatus::Connecting;
            state.generation
        };
        let (client, defaults) =
            match super::client::HubCatalogClient::device_session(&endpoint, http.clone()).await {
                Ok(value) => value,
                Err(error) => {
                    self.fail(generation, error).await;
                    return Err(error);
                }
            };
        let result = async {
            let catalog = client.catalog().await?;
            let mut proposed = self.inner.state.lock().unwrap().settings.clone();
            Self::check_saved_catalog(&proposed, &catalog)?;
            proposed.endpoint = endpoint;
            proposed.hub_id = Some(catalog.hub_id.clone());
            let mut confirmed = [None, None, None];
            let mut followed_from = [None, None, None];
            let recommendations = Self::reviewed_defaults(&catalog, defaults)?;
            for context in HubReviewContext::ALL {
                let (review, followed) = if context.check_review(&proposed, &catalog).is_ok() {
                    (context.review(&proposed).clone(), false)
                } else {
                    let carried = context.carried_review(
                        &proposed,
                        &catalog,
                        recommendations[context.index()].as_ref(),
                    );
                    (carried, true)
                };
                let Some(review) = review else {
                    continue;
                };
                match client.review(context, &review).await {
                    Ok(()) => {
                        if followed {
                            followed_from[context.index()] = context
                                .review(&proposed)
                                .clone()
                                .zip(context.baseline(&proposed).cloned());
                            context.set(&mut proposed, review.clone(), &catalog);
                        }
                        confirmed[context.index()] = Some(review);
                    }
                    Err(_) if context == HubReviewContext::Approve => {}
                    Err(error) => return Err(error),
                }
            }
            for context in HubReviewContext::ALL {
                if context.review(&proposed).is_none() {
                    if let Some(review) = recommendations[context.index()].clone() {
                        client.review(context, &review).await?;
                        context.set(&mut proposed, review.clone(), &catalog);
                        match context {
                            HubReviewContext::Main => proposed.main_uses_default = true,
                            HubReviewContext::SideChat => proposed.side_chat_uses_default = true,
                            HubReviewContext::Approve => proposed.approve_uses_default = true,
                        }
                        confirmed[context.index()] = Some(review);
                    }
                }
            }
            // Mode is derived from device configuration; keep durable legacy readers consistent.
            if proposed.main_review.is_some() {
                proposed.main_mode = HubRouteMode::Hub;
            }
            if proposed.side_chat_review.is_some() {
                proposed.side_chat_mode = HubRouteMode::Hub;
            }
            if proposed.approve_review.is_some() {
                proposed.approve_mode = HubRouteMode::Hub;
            }
            let managed = self.managed_endpoint();
            let mut state = self.inner.state.lock().unwrap();
            if state.generation != generation {
                return Err(HubError::ConnectionChanged);
            }
            if proposed != state.settings {
                state.settings = self.persisted_store()?.save(&proposed)?;
            }
            state.catalog = Some(catalog);
            state.recommendations = recommendations;
            state.client = Some(client.clone());
            state.confirmed = confirmed;
            // Repeated automatic follows keep the oldest unsaved origin for comparison.
            for (current, followed) in state.followed_from.iter_mut().zip(followed_from) {
                if current.is_none() {
                    *current = followed;
                }
            }
            state.status = HubConnectionStatus::Connected;
            state.error = None;
            *self.inner.network_http.lock().unwrap() = Some(http);
            Ok((
                state.projection(managed.as_deref()),
                state.cancellation.clone(),
            ))
        }
        .await;
        match result {
            Ok((projection, cancel)) => {
                self.start_heartbeat(generation, client.heartbeat_interval_ms, cancel);
                Ok(projection)
            }
            Err(error) => {
                client.disconnect().await;
                self.fail(generation, error).await;
                Err(error)
            }
        }
    }

    pub fn projection_now(&self) -> HubConnectionProjection {
        let managed = self.managed_endpoint();
        self.inner
            .state
            .lock()
            .expect("Hub state lock poisoned")
            .projection(managed.as_deref())
    }

    fn revoke(client: Option<RegisteredHubClient>) {
        if let Some(client) = client {
            tokio::spawn(async move {
                client.disconnect().await;
            });
        }
    }

    async fn fail(&self, generation: u64, error: HubError) {
        let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
        if state.generation != generation {
            return;
        }
        state.status = HubConnectionStatus::Error;
        state.error = Some(error);
        state.confirmed = [None, None, None];
        state.cancellation.cancel();
        Self::revoke(state.client.take());
    }

    pub async fn connect(
        &self,
        endpoint: String,
        token: String,
        label: String,
        expected_settings_revision: String,
        expected_connection_generation: String,
    ) -> Result<HubConnectionProjection, HubError> {
        if !bounded_text(&label, 256) {
            return Err(HubError::InvalidConnection);
        }
        let endpoint = validated_endpoint(&endpoint)?.to_string();
        let bootstrap = HubCatalogClient::new(&endpoint, &token, 5_000)?;
        drop(token);
        let generation = {
            let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
            state.check_generation(&expected_connection_generation)?;
            state.check_settings(&expected_settings_revision)?;
            if self.persisted_store()?.load()? != state.settings {
                return Err(HubError::SettingsChanged);
            }
            Self::revoke(state.advance()?);
            state.status = HubConnectionStatus::Connecting;
            state.catalog = None;
            *self.inner.network_http.lock().unwrap() = None;
            state.generation
        };
        let client = match bootstrap.register(&label).await {
            Ok(client) => client,
            Err(error) => {
                self.fail(generation, error).await;
                return Err(error);
            }
        };
        if self
            .inner
            .state
            .lock()
            .expect("Hub state lock poisoned")
            .generation
            != generation
        {
            Self::revoke(Some(client));
            return Err(HubError::ConnectionChanged);
        }
        let catalog = match client.catalog().await {
            Ok(catalog) => catalog,
            Err(error) => {
                Self::revoke(Some(client));
                self.fail(generation, error).await;
                return Err(error);
            }
        };
        let managed = self.managed_endpoint();
        let result = {
            let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
            (|| -> Result<_, HubError> {
                state.check_generation(&generation.to_string())?;
                state.check_settings(&expected_settings_revision)?;
                if self.persisted_store()?.load()? != state.settings {
                    return Err(HubError::SettingsChanged);
                }
                // A server replacement at the saved endpoint requires explicit user action; it
                // cannot silently inherit old reviews. An explicit endpoint switch clears both.
                if state.settings.endpoint == endpoint
                    && state
                        .settings
                        .hub_id
                        .as_ref()
                        .is_some_and(|id| id != &catalog.hub_id)
                {
                    return Err(HubError::DifferentHub);
                }
                if state.settings.hub_id.as_ref() == Some(&catalog.hub_id) {
                    Self::check_saved_catalog(&state.settings, &catalog)?;
                }
                let mut proposed = state.settings.clone();
                if proposed.endpoint != endpoint
                    || proposed.hub_id.as_ref() != Some(&catalog.hub_id)
                {
                    proposed.main_review = None;
                    proposed.side_chat_review = None;
                    proposed.approve_review = None;
                    proposed.main_uses_default = false;
                    proposed.side_chat_uses_default = false;
                    proposed.approve_uses_default = false;
                    proposed.main_catalog_baseline = None;
                    proposed.side_chat_catalog_baseline = None;
                    proposed.approve_catalog_baseline = None;
                    proposed.main_mode = HubRouteMode::Direct;
                    proposed.side_chat_mode = HubRouteMode::Direct;
                    proposed.approve_mode = HubRouteMode::Direct;
                }
                proposed.endpoint = endpoint;
                proposed.hub_id = Some(catalog.hub_id.clone());
                proposed.label = label;
                if proposed != state.settings {
                    state.settings = self.persisted_store()?.save(&proposed)?;
                }
                state.client = Some(client.clone());
                state.recommendations =
                    Self::reviewed_defaults(&catalog, catalog.default_selections.clone())?;
                state.catalog = Some(catalog);
                state.status = HubConnectionStatus::Connected;
                state.error = None;
                Ok((
                    state.projection(managed.as_deref()),
                    state.cancellation.clone(),
                ))
            })()
        };
        match result {
            Ok((projection, cancellation)) => {
                self.start_heartbeat(generation, client.heartbeat_interval_ms, cancellation);
                Ok(projection)
            }
            Err(error) => {
                Self::revoke(Some(client));
                self.fail(generation, error).await;
                Err(error)
            }
        }
    }

    pub async fn disconnect(
        &self,
        expected_connection_generation: String,
    ) -> Result<HubConnectionProjection, HubError> {
        let managed = self.managed_endpoint();
        let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
        state.check_generation(&expected_connection_generation)?;
        Self::revoke(state.advance()?);
        state.status = if state.storage_error.is_some() {
            HubConnectionStatus::Error
        } else {
            HubConnectionStatus::Disconnected
        };
        Ok(state.projection(managed.as_deref()))
    }

    /// Window close and app exit always invalidate pending work before revoking the registration.
    pub async fn shutdown(&self) {
        let client = {
            let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
            let client = state.advance().ok().flatten();
            state.status = HubConnectionStatus::Disconnected;
            client
        };
        if let Some(client) = client {
            client.disconnect().await;
        }
    }

    pub async fn refresh(
        &self,
        expected_connection_generation: String,
    ) -> Result<HubConnectionProjection, HubError> {
        if let Some(endpoint) = self.managed_endpoint() {
            self.inner
                .state
                .lock()
                .unwrap()
                .check_generation(&expected_connection_generation)?;
            let http = self
                .inner
                .network_http
                .lock()
                .unwrap()
                .clone()
                .ok_or(HubError::Unavailable)?;
            // Refresh the public default as well as the catalog; the old confirmed selection
            // remains a review gate until the user saves the new default explicitly.
            return self
                .connect_device(&endpoint, http, true, Some(&expected_connection_generation))
                .await;
        }
        let (client, generation) = {
            let state = self.inner.state.lock().expect("Hub state lock poisoned");
            state.check_generation(&expected_connection_generation)?;
            (
                state.client.clone().ok_or(HubError::Unavailable)?,
                state.generation,
            )
        };
        let result = client.catalog().await;
        let managed = self.managed_endpoint();
        let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
        state.check_generation(&generation.to_string())?;
        match result {
            Ok(catalog) => {
                // An explicit refresh and the heartbeat can finish projection out of order.
                // The HTTP client already validated these serialized observations; retain the
                // newer accepted catalog instead of treating delayed delivery as server rollback.
                if state
                    .catalog
                    .as_ref()
                    .is_some_and(|current| current.revision > catalog.revision)
                {
                    return Ok(state.projection(managed.as_deref()));
                }
                if let Some(previous) = &state.catalog {
                    catalog.diff(previous)?;
                }
                state.recommendations =
                    Self::reviewed_defaults(&catalog, catalog.default_selections.clone())?;
                state.catalog = Some(catalog);
                state.error = None;
                Ok(state.projection(managed.as_deref()))
            }
            Err(error) => {
                state.error = Some(error);
                state.status = HubConnectionStatus::Stale;
                state.confirmed = [None, None, None];
                state.cancellation.cancel();
                Self::revoke(state.client.take());
                Err(error)
            }
        }
    }

    pub async fn save_review(
        &self,
        context: HubReviewContext,
        selection: HubSelection,
        expected_hub_id: String,
        expected_catalog_revision: CatalogRevision,
        expected_settings_revision: String,
        expected_connection_generation: String,
    ) -> Result<HubConnectionProjection, HubError> {
        self.save_review_with_source(
            context,
            selection,
            expected_hub_id,
            expected_catalog_revision,
            expected_settings_revision,
            expected_connection_generation,
            false,
        )
        .await
    }

    pub async fn save_review_with_source(
        &self,
        context: HubReviewContext,
        selection: HubSelection,
        expected_hub_id: String,
        expected_catalog_revision: CatalogRevision,
        expected_settings_revision: String,
        expected_connection_generation: String,
        use_hub_default: bool,
    ) -> Result<HubConnectionProjection, HubError> {
        let _context_owner = self.inner.reviews[context.index()].lock().await;
        let (client, review, generation) = {
            let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
            state.check_generation(&expected_connection_generation)?;
            state.check_settings(&expected_settings_revision)?;
            if state.active[context.index()].is_some()
                || (context == HubReviewContext::Approve && state.approve_active())
            {
                return Err(HubError::RouteBusy);
            }
            if state.status != HubConnectionStatus::Connected {
                return Err(HubError::Unavailable);
            }
            let client = state.client.clone().ok_or(HubError::Unavailable)?;
            let catalog = state.catalog.as_ref().ok_or(HubError::Unavailable)?;
            let selection = if use_hub_default {
                state.recommendations[context.index()]
                    .as_ref()
                    .filter(|review| review.reviewed_revision == catalog.revision)
                    .ok_or(HubError::ReviewRequired)?
                    .selection
                    .clone()
            } else {
                selection
            };
            let review = ReviewedHubSelection::review(
                catalog,
                &expected_hub_id,
                expected_catalog_revision,
                selection,
            )?;
            let mut proposed = state.settings.clone();
            context.set(&mut proposed, review.clone(), catalog);
            match context {
                HubReviewContext::Main => proposed.main_uses_default = use_hub_default,
                HubReviewContext::SideChat => proposed.side_chat_uses_default = use_hub_default,
                HubReviewContext::Approve => proposed.approve_uses_default = use_hub_default,
            }
            // Local durability precedes remote confirmation. Failure never rolls a newer save
            // back; the durable choice remains visibly unconfirmed and can be explicitly retried.
            state.settings = self.persisted_store()?.save(&proposed)?;
            state.confirmed[context.index()] = None;
            state.followed_from[context.index()] = None;
            (client, review, state.generation)
        };
        let result = client.review(context, &review).await;
        let managed = self.managed_endpoint();
        let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
        state.check_generation(&generation.to_string())?;
        if context.review(&state.settings).as_ref() != Some(&review) {
            return Err(HubError::SettingsChanged);
        }
        match result {
            Ok(()) => {
                review.check_admission(state.catalog.as_ref().ok_or(HubError::Unavailable)?)?;
                if state.status != HubConnectionStatus::Connected {
                    return Err(HubError::Unavailable);
                }
                state.confirmed[context.index()] = Some(review);
                state.error = None;
                Ok(state.projection(managed.as_deref()))
            }
            Err(error) => {
                state.record_review_rejection(context, review.reviewed_revision, error);
                Err(error)
            }
        }
    }

    fn start_heartbeat(&self, generation: u64, interval_ms: u64, cancellation: CancellationToken) {
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            // The Hub drops presence after 30 s. A failed exchange must not
            // extend that window or revoke a healthy in-flight generation.
            let window = Duration::from_secs(30);
            let interval = Duration::from_millis(interval_ms.min(10_000));
            let mut delay = interval;
            let mut expires = tokio::time::Instant::now() + window;
            loop {
                tokio::select! {
                    _ = cancellation.cancelled() => break,
                    _ = tokio::time::sleep_until(expires) => {
                        if let Some(inner) = weak.upgrade() {
                            HubConnection {inner}.mark_stale(generation, HubError::Deadline).await;
                        }
                        break;
                    },
                    _ = tokio::time::sleep(delay) => {}
                }
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let service = HubConnection { inner };
                let (client, previous_revision, activity, active_turns) = {
                    let state = service.inner.state.lock().expect("Hub state lock poisoned");
                    if state.generation != generation {
                        break;
                    }
                    let Some(client) = state.client.clone() else {
                        break;
                    };
                    (
                        client,
                        state.catalog.as_ref().map(|catalog| catalog.revision),
                        if state
                            .active
                            .iter()
                            .flatten()
                            .any(|active| active.display.phase == "running")
                            || state
                                .delegated_active
                                .values()
                                .any(|(_, active)| active.display.phase == "running")
                        {
                            "running"
                        } else if state.active.iter().any(Option::is_some)
                            || !state.delegated_active.is_empty()
                        {
                            "waiting"
                        } else {
                            "idle"
                        },
                        HubReviewContext::ALL
                            .into_iter()
                            .filter_map(|context| {
                                state.active[context.index()]
                                    .as_ref()
                                    .filter(|active| !active.cancel.is_cancelled())
                                    .map(|active| (context, active.display.turn_id.clone(), false))
                            })
                            .chain(
                                state
                                    .delegated_active
                                    .iter()
                                    .filter(|(_, (_, active))| !active.cancel.is_cancelled())
                                    .map(|(turn, (context, _))| (*context, turn.clone(), true)),
                            )
                            .collect::<Vec<_>>(),
                    )
                };
                let result = tokio::select! {
                    _ = cancellation.cancelled() => break,
                    r = tokio::time::timeout_at(expires,client.heartbeat(activity,&active_turns)) => r.unwrap_or(Err(HubError::Deadline)),
                };
                match result {
                    Ok(_) => {
                        expires = tokio::time::Instant::now() + window;
                        delay = interval;
                    }
                    Err(HubError::Unavailable | HubError::Deadline)
                        if tokio::time::Instant::now() < expires =>
                    {
                        delay = interval.min(Duration::from_secs(1));
                        continue;
                    }
                    _ => {}
                }
                match result {
                    Ok(revision)
                        if previous_revision.is_some_and(|previous| revision < previous) =>
                    {
                        service
                            .mark_stale(generation, HubError::RevisionRollback)
                            .await;
                        break;
                    }
                    Ok(revision) if Some(revision) != previous_revision => {
                        let needs_refresh = {
                            let mut state =
                                service.inner.state.lock().expect("Hub state lock poisoned");
                            if state.generation != generation {
                                break;
                            }
                            if state
                                .catalog
                                .as_ref()
                                .is_none_or(|catalog| revision > catalog.revision)
                            {
                                state.confirmed = [None, None, None];
                                state.error = Some(HubError::ReviewRequired);
                                true
                            } else {
                                false
                            }
                        };
                        // Invalidate review immediately, then fetch the canonical catalog:
                        // presence revision alone is not authority for its model contents.
                        if needs_refresh {
                            match service.refresh(generation.to_string()).await {
                                // Device refresh replaces the registration, so it must wait
                                // for all captured Main/Side/delegated routes to finish.
                                // Keep their heartbeat alive and use this same owner to
                                // retry; Connected must not silently lose its liveness loop.
                                Ok(_) | Err(HubError::RouteBusy) => {}
                                Err(_) => break,
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        service.mark_stale(generation, error).await;
                        break;
                    }
                }
            }
        });
    }

    async fn mark_stale(&self, generation: u64, error: HubError) {
        let mut state = self.inner.state.lock().expect("Hub state lock poisoned");
        if state.generation != generation {
            return;
        }
        state.error = Some(error);
        state.status = HubConnectionStatus::Stale;
        state.confirmed = [None, None, None];
        state.cancellation.cancel();
        Self::revoke(state.client.take());
    }
}

#[cfg(test)]
mod tests;
