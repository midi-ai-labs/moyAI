use super::*;
use crate::hub::HubWaitPolicy;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use tokio::sync::{Notify, Semaphore};

const BOOTSTRAP: &str = "bootstrap-secret-01234567890123456789";
const CHAT_REPLY: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hub response\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

struct ServerState {
    supports_delegated: AtomicBool,
    prepare_response: std::sync::Mutex<Value>,
    prepares: std::sync::Mutex<Vec<Value>>,
    block_prepare: AtomicBool,
    prepare_started: Notify,
    prepare_gate: Semaphore,
    closes: std::sync::Mutex<Vec<Value>>,
    block_close: AtomicBool,
    close_started: Notify,
    close_gate: Semaphore,
    closes_completed: AtomicUsize,
    gateway_requests: std::sync::Mutex<Vec<(Value, String, bool)>>,
    chat_stream: std::sync::Mutex<String>,
    responses_stream: std::sync::Mutex<String>,
    reject_gateway_review: AtomicBool,
    hub_id: std::sync::Mutex<String>,
    catalog_override: std::sync::Mutex<Value>,
    revision: AtomicU64,
    registrations: AtomicUsize,
    heartbeats: AtomicUsize,
    activities: std::sync::Mutex<Vec<String>>,
    heartbeat_turns: std::sync::Mutex<Vec<Value>>,
    catalogs: AtomicUsize,
    block_catalog: AtomicBool,
    catalog_started: Notify,
    catalog_gate: Semaphore,
    sessions: std::sync::Mutex<BTreeMap<String, String>>,
    reviews: std::sync::Mutex<BTreeMap<(String, String), Value>>,
    reject_review: AtomicBool,
    fail_one_heartbeat: AtomicBool,
    reject_heartbeat: AtomicBool,
    block_registration: AtomicBool,
    registration_started: Notify,
    registration_gate: Semaphore,
    block_main_review: AtomicBool,
    review_started: Notify,
    review_gate: Semaphore,
    block_heartbeat: AtomicBool,
    heartbeat_started: Notify,
    heartbeat_gate: Semaphore,
    heartbeat_interval_ms: u64,
}

struct Server {
    endpoint: String,
    state: Arc<ServerState>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn bearer(headers: &HeaderMap) -> &str {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}
fn authenticated(state: &ServerState, headers: &HeaderMap, id: &str) -> bool {
    state
        .sessions
        .lock()
        .unwrap()
        .get(id)
        .is_some_and(|token| bearer(headers) == format!("Bearer {token}"))
}
fn token(id: &str) -> String {
    format!("client-token-01234567890123456789-{id}")
}
fn denied() -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"error":"unauthorized"})),
    )
}

async fn register(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if bearer(&headers) != format!("Bearer {BOOTSTRAP}") {
        return denied();
    }
    assert!(!body["label"].as_str().unwrap().is_empty());
    let id = format!(
        "desktop-{}",
        state.registrations.fetch_add(1, Ordering::SeqCst)
    );
    let token = token(&id);
    state
        .sessions
        .lock()
        .unwrap()
        .insert(id.clone(), token.clone());
    if state.block_registration.load(Ordering::SeqCst) {
        state.registration_started.notify_one();
        state.registration_gate.acquire().await.unwrap().forget();
    }
    (
        StatusCode::OK,
        Json(
            json!({"id":id,"client_token":token,"hub_id":*state.hub_id.lock().unwrap(),
        "revision":state.revision.load(Ordering::SeqCst).to_string(),
        "identity_scope":"server_session","heartbeat_interval_ms":state.heartbeat_interval_ms,"supports_turn_heartbeat":true,
        "supports_delegated_execution":state.supports_delegated.load(Ordering::SeqCst)}),
        ),
    )
}
async fn catalog(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if !state
        .sessions
        .lock()
        .unwrap()
        .values()
        .any(|token| bearer(&headers) == format!("Bearer {token}"))
    {
        return denied();
    }
    state.catalogs.fetch_add(1, Ordering::SeqCst);
    if state.block_catalog.load(Ordering::SeqCst) {
        state.catalog_started.notify_one();
        state.catalog_gate.acquire().await.unwrap().forget();
    }
    let mut catalog = json!({"hub_id":*state.hub_id.lock().unwrap(), "software_version":"0.1.0",
        "revision":state.revision.load(Ordering::SeqCst).to_string(),"changes":[],
        "models":[{"id":"fast","label":"Fast","capabilities":["chat"]},
        {"id":"deep","label":"Deep","capabilities":["chat"]}]});
    for (key, value) in state.catalog_override.lock().unwrap().as_object().unwrap() {
        catalog[key] = value.clone();
    }
    (StatusCode::OK, Json(catalog))
}
async fn register_device(State(state): State<Arc<ServerState>>) -> (StatusCode, Json<Value>) {
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {BOOTSTRAP}").parse().unwrap(),
    );
    let (status, Json(mut body)) = register(
        State(state.clone()),
        headers,
        Json(json!({"label":"worker"})),
    )
    .await;
    body["identity_scope"] = json!("device_session");
    body["default_selection"] = serde_json::to_value(selection("fast")).unwrap();
    if let Some(defaults) = state
        .catalog_override
        .lock()
        .unwrap()
        .get("default_selections")
    {
        body["default_selections"] = defaults.clone();
    }
    (status, Json(body))
}
async fn heartbeat(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    state.heartbeats.fetch_add(1, Ordering::SeqCst);
    if state.fail_one_heartbeat.swap(false, Ordering::SeqCst) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"unavailable"})),
        );
    }
    if state.reject_heartbeat.load(Ordering::SeqCst)
        || !authenticated(&state, &headers, body["id"].as_str().unwrap())
    {
        return denied();
    }
    let activity = body["activity"].as_str().unwrap();
    assert!(matches!(activity, "idle" | "waiting" | "running"));
    state.activities.lock().unwrap().push(activity.into());
    state
        .heartbeat_turns
        .lock()
        .unwrap()
        .push(body["active_turns"].clone());
    let revision = state.revision.load(Ordering::SeqCst).to_string();
    if state.block_heartbeat.load(Ordering::SeqCst) {
        state.heartbeat_started.notify_one();
        state.heartbeat_gate.acquire().await.unwrap().forget();
    }
    (
        StatusCode::OK,
        Json(json!({"id":body["id"],"revision":revision})),
    )
}
async fn review(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let id = body["id"].as_str().unwrap();
    if !authenticated(&state, &headers, id) {
        return denied();
    }
    if state.reject_review.load(Ordering::SeqCst) {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error":"review_required"})),
        );
    }
    if body["context"] == "main" && state.block_main_review.load(Ordering::SeqCst) {
        state.review_started.notify_one();
        state.review_gate.acquire().await.unwrap().forget();
    }
    state.reviews.lock().unwrap().insert(
        (
            id.to_string(),
            body["context"].as_str().unwrap().to_string(),
        ),
        body["selection"].clone(),
    );
    (
        StatusCode::OK,
        Json(
            json!({"id":id,"context":body["context"],"reviewed_revision":body["reviewed_revision"]}),
        ),
    )
}
async fn disconnect(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let id = body["id"].as_str().unwrap();
    if !authenticated(&state, &headers, id) {
        return denied();
    }
    state.sessions.lock().unwrap().remove(id);
    (StatusCode::OK, Json(json!({"id":id,"disconnected":true})))
}

async fn prepare(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if !authenticated(&state, &headers, body["id"].as_str().unwrap()) {
        return denied();
    }
    state.prepares.lock().unwrap().push(body);
    if state.block_prepare.load(Ordering::SeqCst) {
        state.prepare_started.notify_one();
        state.prepare_gate.acquire().await.unwrap().forget();
        return (
            StatusCode::CONFLICT,
            Json(
                json!({"error":"review_required","current_revision":state.revision.load(Ordering::SeqCst).to_string()}),
            ),
        );
    }
    (
        StatusCode::OK,
        Json(state.prepare_response.lock().unwrap().clone()),
    )
}

async fn close_turn(
    State(state): State<Arc<ServerState>>,
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if !authenticated(&state, &headers, body["id"].as_str().unwrap()) {
        return denied();
    }
    let mut observed = body.clone();
    observed["path"] = json!(uri.path());
    state.closes.lock().unwrap().push(observed);
    if state.block_close.load(Ordering::SeqCst) {
        state.close_started.notify_one();
        state.close_gate.acquire().await.unwrap().forget();
    }
    state.closes_completed.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::OK,
        Json(
            json!({"id":body["id"],"context":body["context"],"turn_id":body["turn_id"],"closed":true}),
        ),
    )
}

async fn gateway(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    state.gateway_requests.lock().unwrap().push((
        body,
        bearer(&headers).into(),
        headers.contains_key("x-direct-secret"),
    ));
    if state.reject_gateway_review.load(Ordering::SeqCst) {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error":"review_required"})),
        )
            .into_response();
    }
    (
        [("content-type", "text/event-stream")],
        state.chat_stream.lock().unwrap().clone(),
    )
        .into_response()
}

async fn responses_gateway(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    state.gateway_requests.lock().unwrap().push((
        body,
        bearer(&headers).into(),
        headers.contains_key("x-direct-secret"),
    ));
    (
        [("content-type", "text/event-stream")],
        state.responses_stream.lock().unwrap().clone(),
    )
        .into_response()
}

impl Server {
    async fn start(interval: u64) -> Self {
        let state = Arc::new(ServerState {
            supports_delegated: AtomicBool::new(true),
            prepare_response: std::sync::Mutex::new(
                json!({"state":"waiting","reason":"busy","retry_after_ms":100}),
            ),
            prepares: Default::default(),
            block_prepare: AtomicBool::new(false),
            prepare_started: Notify::new(),
            prepare_gate: Semaphore::new(0),
            closes: Default::default(),
            block_close: AtomicBool::new(false),
            close_started: Notify::new(),
            close_gate: Semaphore::new(0),
            closes_completed: AtomicUsize::new(0),
            gateway_requests: Default::default(),
            chat_stream: std::sync::Mutex::new(CHAT_REPLY.into()),
            responses_stream: Default::default(),
            reject_gateway_review: AtomicBool::new(false),
            hub_id: std::sync::Mutex::new("hub-test".into()),
            revision: AtomicU64::new(1),
            registrations: AtomicUsize::new(0),
            catalog_override: std::sync::Mutex::new(json!({})),
            heartbeats: AtomicUsize::new(0),
            activities: Default::default(),
            heartbeat_turns: Default::default(),
            catalogs: AtomicUsize::new(0),
            block_catalog: AtomicBool::new(false),
            catalog_started: Notify::new(),
            catalog_gate: Semaphore::new(0),
            sessions: Default::default(),
            reviews: Default::default(),
            reject_review: AtomicBool::new(false),
            fail_one_heartbeat: AtomicBool::new(false),
            reject_heartbeat: AtomicBool::new(false),
            block_registration: AtomicBool::new(false),
            registration_started: Notify::new(),
            registration_gate: Semaphore::new(0),
            block_main_review: AtomicBool::new(false),
            review_started: Notify::new(),
            review_gate: Semaphore::new(0),
            block_heartbeat: AtomicBool::new(false),
            heartbeat_started: Notify::new(),
            heartbeat_gate: Semaphore::new(0),
            heartbeat_interval_ms: interval,
        });
        let router = Router::new()
            .route("/v1/network/model-session", post(register_device))
            .route("/v1/clients/register", post(register))
            .route("/v1/catalog", get(catalog))
            .route("/v1/clients/heartbeat", post(heartbeat))
            .route("/v1/clients/review", post(review))
            .route("/v1/clients/disconnect", post(disconnect))
            .route("/v1/requests/prepare", post(prepare))
            .route("/v1/turns/finish", post(close_turn))
            .route("/v1/turns/cancel", post(close_turn))
            .route("/r/{permit}/v1/chat/completions", post(gateway))
            .route("/r/permit-1/v1/responses", post(responses_gateway))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            endpoint,
            state,
            task,
        }
    }
}

fn store(temp: &tempfile::TempDir) -> HubSettingsStore {
    HubSettingsStore::new(
        camino::Utf8PathBuf::from_path_buf(temp.path().join("hub-settings.json")).unwrap(),
    )
}

#[tokio::test]
async fn shared_worker_reviews_saved_main_rejects_plaintext_gateway_and_stale_selection() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let saved = store(&temp).load().unwrap();
    let http = || {
        crate::device_network::ManagedHubHttp::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
        )
    };
    let route = HubConnection::device_worker_route_with_settings(
        &server.endpoint,
        http(),
        Some(saved.clone()),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(route.logical_model(), "deep");
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    let mut output = Output::default();
    let error = route
        .client()
        .stream_chat(route_request(), CancellationToken::new(), &mut output)
        .await
        .unwrap_err();
    // This control-plane fixture advertises a legacy HTTP gateway. Device sessions must
    // reject it; the selected model still reaches the authenticated prepare boundary.
    assert!(matches!(
        error,
        crate::error::LlmError::Hub(HubError::InvalidCatalog)
    ));
    let request = server.state.prepares.lock().unwrap()[0].clone();
    assert_eq!(request["context"], "main");
    assert_eq!(request["reviewed_revision"], "1");
    let key = (
        request["id"].as_str().unwrap().to_string(),
        "main".to_string(),
    );
    assert_eq!(
        server.state.reviews.lock().unwrap()[&key]["preferred_model_id"],
        "deep"
    );
    assert!(output.text.is_empty());
    assert_eq!(server.state.gateway_requests.lock().unwrap().len(), 0);
    route.finish().await;
    server.state.revision.store(2, Ordering::SeqCst);
    // A newer catalog that still offers the saved model is followed for this run only.
    let followed = HubConnection::device_worker_route_with_settings(
        &server.endpoint,
        http(),
        Some(saved.clone()),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(followed.logical_model(), "deep");
    followed.finish().await;
    assert_eq!(store(&temp).load().unwrap(), saved);
    *server.state.catalog_override.lock().unwrap() =
        json!({"models":[{"id":"fast","label":"Fast","capabilities":["chat"]}]});
    server.state.revision.store(3, Ordering::SeqCst);
    let error = HubConnection::device_worker_route_with_settings(
        &server.endpoint,
        http(),
        Some(saved),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(error, HubError::ReviewRequired);
    assert_eq!(server.state.gateway_requests.lock().unwrap().len(), 0);
    let first = HubConnection::device_worker_route_with_settings(
        &server.endpoint,
        http(),
        Some(HubSettings::default()),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(first.logical_model(), "fast");
    first.finish().await;
    service.shutdown().await;
}

#[tokio::test]
async fn captured_managed_refresh_cannot_reconnect_after_local_reset() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let http = crate::device_network::ManagedHubHttp::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
    );
    let connected = service
        .connect_device(&server.endpoint, http.clone(), true, None)
        .await
        .unwrap();
    // Pause at refresh's real admission boundary, after it captured endpoint, client and
    // expected generation. Reset wins before connect_device can advance that generation.
    let captured_generation = connected.connection_generation;
    let registrations = server.state.registrations.load(Ordering::SeqCst);
    let reset = service.reset_local().await.unwrap();
    assert_eq!(
        service
            .connect_device(
                &server.endpoint,
                http.clone(),
                true,
                Some(&captured_generation)
            )
            .await
            .unwrap_err(),
        HubError::ConnectionChanged
    );
    assert_eq!(
        server.state.registrations.load(Ordering::SeqCst),
        registrations
    );
    assert_eq!(
        serde_json::to_value(service.projection_now()).unwrap(),
        serde_json::to_value(reset).unwrap()
    );
    // A new explicit connection remains possible; only the captured old operation is stale.
    service
        .connect_device(&server.endpoint, http, true, None)
        .await
        .unwrap();
    assert_eq!(
        server.state.registrations.load(Ordering::SeqCst),
        registrations + 1
    );
    service.shutdown().await;
}

#[tokio::test]
async fn managed_default_sources_are_independent_durable_and_reset_without_hub_contact() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let service = HubConnection::new(persisted.clone());
    let http = crate::device_network::ManagedHubHttp::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
    );
    service
        .connect_device(&server.endpoint, http, true, None)
        .await
        .unwrap();
    let current = service.projection_now();
    assert_eq!(current.main_mode, HubRouteMode::Hub);
    assert_eq!(current.side_chat_mode, HubRouteMode::Hub);
    assert!(current.main_uses_default && current.side_chat_uses_default);
    assert_eq!(current.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        current.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert!(current.can_enable_main_hub && current.can_enable_side_chat_hub);
    let explicit = save(&service, &current, HubReviewContext::SideChat, "deep")
        .await
        .unwrap();
    assert!(explicit.main_uses_default);
    assert!(!explicit.side_chat_uses_default);
    let loaded = persisted.load().unwrap();
    assert_eq!(loaded.schema_version, 5);
    assert!(loaded.main_uses_default);
    assert!(!loaded.side_chat_uses_default);
    assert_eq!(
        loaded
            .side_chat_review
            .unwrap()
            .selection
            .preferred_model_id,
        "deep"
    );
    drop(server);
    service.reset_local().await.unwrap();
    let reset = persisted.load().unwrap();
    assert!(reset.endpoint.is_empty());
    assert!(reset.main_review.is_none() && reset.side_chat_review.is_none());
    assert!(!reset.main_uses_default && !reset.side_chat_uses_default);
}

#[tokio::test]
async fn managed_rejoin_reconfirms_unchanged_models_and_follows_newer_hub_catalogs() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let service = HubConnection::new(persisted.clone());
    let http = crate::device_network::ManagedHubHttp::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
    );
    let first = service
        .connect_device(&server.endpoint, http.clone(), true, None)
        .await
        .unwrap();
    let explicit = save(&service, &first, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let saved = persisted.load().unwrap();
    let rejoined = service
        .connect_device(&server.endpoint, http.clone(), true, None)
        .await
        .unwrap();
    assert_eq!(rejoined.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        rejoined.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(rejoined.settings_revision, explicit.settings_revision);
    assert!(rejoined.main_auto_update.is_none());
    assert_eq!(persisted.load().unwrap(), saved);

    // An administrator edits the Hub (here: a new Hub version and an unrelated model).
    server.state.revision.store(2, Ordering::SeqCst);
    *server.state.catalog_override.lock().unwrap() = json!({"software_version":"0.2.0",
        "models":[{"id":"fast","label":"Fast","capabilities":["chat"]},
        {"id":"deep","label":"Deep","capabilities":["chat"]},
        {"id":"new","label":"New","capabilities":["chat"]}]});
    let changed = service
        .connect_device(&server.endpoint, http.clone(), true, None)
        .await
        .unwrap();
    assert_eq!(changed.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        changed.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert!(changed.can_enable_main_hub && changed.can_enable_side_chat_hub);
    assert_eq!(changed.error, None);
    let followed = persisted.load().unwrap();
    let main = followed.main_review.as_ref().unwrap();
    assert_eq!(main.reviewed_revision, CatalogRevision::new(2).unwrap());
    assert_eq!(main.selection, selection("deep"));
    assert!(!followed.main_uses_default && followed.side_chat_uses_default);
    assert_eq!(
        followed.main_catalog_baseline.as_ref().unwrap().revision,
        CatalogRevision::new(2).unwrap()
    );
    let update = changed.main_auto_update.as_ref().unwrap();
    assert_eq!(
        update.status,
        super::super::HubCatalogComparisonStatus::Compared
    );
    assert_eq!(update.reviewed_revision, CatalogRevision::new(1).ok());
    assert_eq!(update.current_revision, CatalogRevision::new(2).ok());
    assert_eq!(update.software_after.as_deref(), Some("0.2.0"));
    assert_eq!(update.models.len(), 1);
    assert_eq!(update.models[0].id, "new");

    // A restart reuses the followed choice; only an explicit save ends the update notice.
    service.shutdown().await;
    let restarted = HubConnection::new(persisted.clone());
    let reconnected = restarted
        .connect_device(&server.endpoint, http.clone(), true, None)
        .await
        .unwrap();
    assert_eq!(
        reconnected.main_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert!(reconnected.main_auto_update.is_none());
    assert_eq!(persisted.load().unwrap(), followed);
    server.state.revision.store(3, Ordering::SeqCst);
    let again = restarted
        .connect_device(&server.endpoint, http, true, None)
        .await
        .unwrap();
    assert!(again.main_auto_update.is_some());
    let saved_again = save(&restarted, &again, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    assert!(saved_again.main_auto_update.is_none());
    assert!(saved_again.side_chat_auto_update.is_some());
    restarted.shutdown().await;
}

#[tokio::test]
async fn managed_hub_default_follows_the_new_default_and_removed_choice_stays_unreviewed() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let service = HubConnection::new(persisted.clone());
    let first = service
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    assert!(first.main_uses_default);
    save(&service, &first, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    let before = persisted.load().unwrap();

    // The administrator replaces the standard model and removes the old one.
    server.state.revision.store(2, Ordering::SeqCst);
    *server.state.catalog_override.lock().unwrap() = json!({
        "models":[{"id":"deep","label":"Deep","capabilities":["chat"]}],
        "default_selections":{"main":serde_json::to_value(selection("deep")).unwrap(),
            "side_chat":serde_json::to_value(selection("deep")).unwrap(),"approve":null}});
    let changed = service
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    assert_eq!(changed.main_confirmation, HubReviewConfirmation::Confirmed);
    assert!(changed.can_enable_main_hub);
    assert_eq!(
        changed.main_review.as_ref().unwrap().selection,
        selection("deep")
    );
    assert!(changed.main_uses_default);
    // The explicit Sub choice names a removed model, so it is not replaced silently.
    assert_eq!(
        changed.side_chat_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert!(!changed.can_enable_side_chat_hub);
    assert!(changed.side_chat_auto_update.is_none());
    let after = persisted.load().unwrap();
    assert_eq!(after.side_chat_review, before.side_chat_review);
    assert_eq!(
        after.side_chat_catalog_baseline,
        before.side_chat_catalog_baseline
    );
    assert!(!after.side_chat_uses_default);
    service.shutdown().await;
}

fn managed_http() -> crate::device_network::ManagedHubHttp {
    crate::device_network::ManagedHubHttp::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
    )
}

async fn managed_device_owner(
    temp: &tempfile::TempDir,
    endpoint: &str,
) -> crate::device_network::DeviceNetworkService {
    use crate::storage::{SqliteStore, StoragePaths, StoreBundle};
    let root = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).unwrap();
    let paths = StoragePaths {
        data_dir: root.join("data"),
        database_path: root.join("data/db.sqlite3"),
        truncation_dir: root.join("data/output"),
    };
    let sqlite = SqliteStore::open(&paths).unwrap();
    sqlite.migrate().unwrap();
    let store = StoreBundle::new(sqlite);
    let runtime = crate::app::AppBootstrap::create_process_runtime(store.clone())
        .await
        .unwrap();
    let jobs = crate::remote_agent::RemoteJobService::new(runtime).unwrap();
    let mut config = crate::config::ResolvedConfig::default();
    // The model protocol fixture uses loopback HTTP. Only configured-device
    // route ownership is needed here; no enrollment or device polling is run.
    config.device_network.hub_url = endpoint.into();
    let publish = crate::mcp_publish::PublishService::new(
        root.join("manual-publish.json"),
        store.clone(),
        config.clone(),
    );
    crate::device_network::DeviceNetworkService::new(
        root.join("device"),
        store,
        config,
        jobs,
        publish,
    )
}

async fn managed_revision_during_active_scope(context: HubReviewContext, delegated: bool) {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let device = managed_device_owner(&temp, &server.endpoint).await;
    let service = HubConnection::new(persisted.clone());
    service.attach_device_network(device.downgrade());
    let connected = service
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    let before = persisted.load().unwrap();
    let cancel = CancellationToken::new();
    let parent = service
        .begin_turn(context, cancel.clone())
        .unwrap()
        .unwrap();
    let route = if delegated {
        let child = parent.fork_delegated(cancel.clone()).unwrap();
        parent.finish().await;
        child
    } else {
        parent
    };
    server.state.revision.store(2, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), async {
        while service.projection_now().error != Some(HubError::ReviewRequired.code()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let pending = service.projection_now();
    assert_eq!(
        pending.connection_generation,
        connected.connection_generation
    );
    assert_eq!(
        pending.catalog.as_ref().unwrap().revision,
        CatalogRevision::new(1).unwrap()
    );
    assert_eq!(server.state.registrations.load(Ordering::SeqCst), 1);
    assert!(!cancel.is_cancelled());
    assert_eq!(route.logical_model(), "fast");
    let heartbeats = server.state.heartbeats.load(Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), async {
        while server.state.heartbeats.load(Ordering::SeqCst) < heartbeats + 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("catalog review must not end heartbeats while an active scope prevents reconnect");
    assert_eq!(server.state.registrations.load(Ordering::SeqCst), 1);
    assert!(!cancel.is_cancelled());
    route.finish().await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let current = service.projection_now();
            if current.status == HubConnectionStatus::Connected
                && current
                    .catalog
                    .as_ref()
                    .is_some_and(|catalog| catalog.revision == CatalogRevision::new(2).unwrap())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the same heartbeat owner must refresh after the final active scope ends");
    // The heartbeat-driven refresh follows the newer catalog without a user save.
    let refreshed = service.projection_now();
    assert_eq!(
        refreshed.main_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(
        refreshed.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert!(refreshed.can_enable_main_hub && refreshed.can_enable_side_chat_hub);
    assert!(refreshed.main_auto_update.is_some() && refreshed.side_chat_auto_update.is_some());
    let followed = persisted.load().unwrap();
    assert_ne!(followed, before);
    assert_eq!(
        followed.main_review.unwrap().reviewed_revision,
        CatalogRevision::new(2).unwrap()
    );
    let side = save(&service, &refreshed, HubReviewContext::SideChat, "deep")
        .await
        .unwrap();
    assert_eq!(side.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        side.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    let heartbeats = server.state.heartbeats.load(Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), async {
        while server.state.heartbeats.load(Ordering::SeqCst) < heartbeats + 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    service.shutdown().await;
    device.shutdown().await;
}

#[tokio::test]
async fn managed_catalog_refresh_keeps_heartbeats_during_main_turn() {
    managed_revision_during_active_scope(HubReviewContext::Main, false).await;
}

#[tokio::test]
async fn managed_catalog_refresh_keeps_heartbeats_during_side_turn() {
    managed_revision_during_active_scope(HubReviewContext::SideChat, false).await;
}

#[tokio::test]
async fn managed_catalog_refresh_keeps_heartbeats_after_parent_finishes_with_active_child() {
    managed_revision_during_active_scope(HubReviewContext::Main, true).await;
}

#[tokio::test]
async fn catalog_restore_rejects_same_revision_replacement_across_reconnect_restart_and_worker() {
    for replacement in [
        json!({"software_version":"0.2.0"}),
        json!({"models":[{"id":"fast","label":"Renamed","capabilities":["chat"]},
            {"id":"deep","label":"Deep","capabilities":["chat","vision"]}]}),
    ] {
        let server = Server::start(60_000).await;
        let temp = tempfile::tempdir().unwrap();
        let persisted = store(&temp);
        let service = HubConnection::new(persisted.clone());
        service
            .connect_device(&server.endpoint, managed_http(), true, None)
            .await
            .unwrap();
        let saved = persisted.load().unwrap();
        let review_count = server.state.reviews.lock().unwrap().len();
        *server.state.catalog_override.lock().unwrap() = replacement;
        assert_eq!(
            service
                .connect_device(&server.endpoint, managed_http(), true, None)
                .await
                .unwrap_err(),
            HubError::InvalidCatalog,
        );
        service.shutdown().await;
        let restarted = HubConnection::new(persisted.clone());
        assert_eq!(
            restarted
                .connect_device(&server.endpoint, managed_http(), true, None)
                .await
                .unwrap_err(),
            HubError::InvalidCatalog,
        );
        let current = restarted.projection_now();
        assert!(!current.can_enable_main_hub && !current.can_enable_side_chat_hub);
        assert_eq!(
            restarted
                .connect(
                    server.endpoint.clone(),
                    BOOTSTRAP.into(),
                    "Desktop".into(),
                    current.settings_revision,
                    current.connection_generation
                )
                .await
                .unwrap_err(),
            HubError::InvalidCatalog,
        );
        assert_eq!(
            HubConnection::device_worker_route_with_settings(
                &server.endpoint,
                managed_http(),
                Some(saved.clone()),
                CancellationToken::new()
            )
            .await
            .unwrap_err(),
            HubError::InvalidCatalog,
        );
        assert_eq!(server.state.reviews.lock().unwrap().len(), review_count);
        assert_eq!(persisted.load().unwrap(), saved);
        assert!(server.state.prepares.lock().unwrap().is_empty());
        restarted.shutdown().await;
    }
}

#[tokio::test]
async fn catalog_restore_rejects_rollback_against_the_newer_independent_review() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let service = HubConnection::new(persisted.clone());
    service
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    server.state.revision.store(2, Ordering::SeqCst);
    let next = service
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    save(&service, &next, HubReviewContext::SideChat, "deep")
        .await
        .unwrap();
    let saved = persisted.load().unwrap();
    service.shutdown().await;
    server.state.revision.store(1, Ordering::SeqCst);
    let restarted = HubConnection::new(persisted.clone());
    assert_eq!(
        restarted
            .connect_device(&server.endpoint, managed_http(), true, None)
            .await
            .unwrap_err(),
        HubError::RevisionRollback,
    );
    assert_eq!(persisted.load().unwrap(), saved);
    assert_eq!(
        HubConnection::device_worker_route_with_settings(
            &server.endpoint,
            managed_http(),
            Some(saved),
            CancellationToken::new(),
        )
        .await
        .unwrap_err(),
        HubError::RevisionRollback,
    );
    restarted.shutdown().await;
}

#[tokio::test]
async fn catalog_restore_missing_legacy_baseline_requires_only_that_context_to_be_saved() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let service = HubConnection::new(persisted.clone());
    service
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    service.shutdown().await;
    let mut legacy = persisted.load().unwrap();
    legacy.main_catalog_baseline = None;
    let legacy = persisted.save(&legacy).unwrap();
    let restarted = HubConnection::new(persisted.clone());
    let connected = restarted
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    assert_eq!(
        connected.main_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert_eq!(
        connected.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(
        connected.main_catalog_comparison.status,
        super::super::HubCatalogComparisonStatus::BaselineUnavailable
    );
    assert_eq!(persisted.load().unwrap(), legacy);
    assert_eq!(
        HubConnection::device_worker_route_with_settings(
            &server.endpoint,
            managed_http(),
            Some(legacy.clone()),
            CancellationToken::new()
        )
        .await
        .unwrap_err(),
        HubError::ReviewRequired,
    );
    let confirmed = save(&restarted, &connected, HubReviewContext::Main, "fast")
        .await
        .unwrap();
    assert_eq!(
        confirmed.main_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(confirmed.side_chat_review, connected.side_chat_review);
    assert_eq!(
        persisted.load().unwrap().side_chat_catalog_baseline,
        legacy.side_chat_catalog_baseline
    );
    let route = HubConnection::device_worker_route_with_settings(
        &server.endpoint,
        managed_http(),
        Some(persisted.load().unwrap()),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    route.finish().await;
    restarted.shutdown().await;
}

#[tokio::test]
async fn catalog_restore_reconnect_ignores_journal_pruning_and_follows_newer_revision() {
    let server = Server::start(60_000).await;
    *server.state.catalog_override.lock().unwrap() =
        json!({"changes":[{"revision":"1","at_ms":1,"summary":"Initial catalog"}]});
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let service = HubConnection::new(persisted.clone());
    service
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    let saved = persisted.load().unwrap();
    service.shutdown().await;
    *server.state.catalog_override.lock().unwrap() = json!({});
    let restarted = HubConnection::new(persisted.clone());
    let connected = restarted
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    assert_eq!(
        connected.main_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(
        connected.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(persisted.load().unwrap(), saved);
    server.state.revision.store(2, Ordering::SeqCst);
    let changed = restarted
        .connect_device(&server.endpoint, managed_http(), true, None)
        .await
        .unwrap();
    assert_eq!(changed.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        changed.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    let side = save(&restarted, &changed, HubReviewContext::SideChat, "deep")
        .await
        .unwrap();
    assert_eq!(side.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        side.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    // The followed Main baseline advances with its review; the journal is never part of it.
    let main_baseline = persisted.load().unwrap().main_catalog_baseline.unwrap();
    assert_eq!(main_baseline.revision, CatalogRevision::new(2).unwrap());
    assert_eq!(
        main_baseline.models,
        saved.main_catalog_baseline.unwrap().models
    );
    restarted.shutdown().await;
}

fn selection(model: &str) -> HubSelection {
    HubSelection {
        allowed_model_ids: [model.to_string()].into(),
        preferred_model_id: model.into(),
        required_capabilities: ["chat".to_string()].into(),
        wait_policy: crate::hub::HubWaitPolicy::WaitForPreferred,
        affinity_turns: 1,
    }
}
async fn connect_service(service: &HubConnection, server: &Server) -> HubConnectionProjection {
    let current = service.projection().await;
    service
        .connect(
            server.endpoint.clone(),
            BOOTSTRAP.into(),
            "My Desktop".into(),
            current.settings_revision,
            current.connection_generation,
        )
        .await
        .unwrap()
}
async fn save(
    service: &HubConnection,
    projection: &HubConnectionProjection,
    context: HubReviewContext,
    model: &str,
) -> Result<HubConnectionProjection, HubError> {
    service
        .save_review(
            context,
            selection(model),
            projection.hub_id.clone().unwrap(),
            projection.catalog.as_ref().unwrap().revision,
            projection.settings_revision.clone(),
            projection.connection_generation.clone(),
        )
        .await
}
async fn until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn strict_store_preserves_corruption_and_uses_canonical_revision_cas() {
    let temp = tempfile::tempdir().unwrap();
    let store = store(&temp);
    let initial = store.load().unwrap();
    assert_eq!(initial.revision, "0");
    let saved = store.save(&initial).unwrap();
    assert_eq!(saved.revision, "1");
    assert_eq!(store.save(&initial).unwrap_err(), HubError::SettingsChanged);
    let path = temp.path().join("hub-settings.json");
    for corrupt in [
        b"{broken".to_vec(),
        {
            let mut value = serde_json::to_value(&saved).unwrap();
            value["revision"] = json!("01");
            serde_json::to_vec(&value).unwrap()
        },
        {
            let mut value = serde_json::to_value(&saved).unwrap();
            value["token"] = json!("must-not-be-accepted");
            serde_json::to_vec(&value).unwrap()
        },
    ] {
        std::fs::write(&path, &corrupt).unwrap();
        assert_eq!(store.load().unwrap_err(), HubError::SettingsInvalid);
        assert_eq!(store.save(&saved).unwrap_err(), HubError::SettingsInvalid);
        assert_eq!(std::fs::read(&path).unwrap(), corrupt);
    }
}

#[test]
fn schema_one_reads_as_direct_and_schema_two_rejects_duplicate_or_missing_modes() {
    let temp = tempfile::tempdir().unwrap();
    let store = store(&temp);
    let path = temp.path().join("hub-settings.json");
    let legacy = r#"{"schema_version":1,"revision":"4","endpoint":"","label":"Desktop","hub_id":null,"main_review":null,"side_chat_review":null}"#;
    std::fs::write(&path, legacy).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded.schema_version, 5);
    assert_eq!(loaded.main_mode, HubRouteMode::Direct);
    assert_eq!(loaded.side_chat_mode, HubRouteMode::Direct);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);
    let saved = store.save(&loaded).unwrap();
    assert_eq!(saved.revision, "5");
    for value in [
        legacy.replace("\"schema_version\":1", "\"schema_version\":2"),
        legacy.replace(
            "\"revision\":\"4\"",
            "\"revision\":\"3\",\"revision\":\"4\"",
        ),
        legacy.replace(
            "\"schema_version\":1",
            "\"schema_version\":1,\"main_mode\":\"direct\"",
        ),
    ] {
        std::fs::write(&path, value).unwrap();
        assert_eq!(store.load().unwrap_err(), HubError::SettingsInvalid);
    }
}

async fn enable(
    service: &HubConnection,
    current: HubConnectionProjection,
    context: HubReviewContext,
) -> HubConnectionProjection {
    service
        .set_route_mode(
            context,
            HubRouteMode::Hub,
            current.settings_revision,
            current.connection_generation,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn role_defaults_are_adopted_independently_and_preserve_saved_choices() {
    let server = Server::start(60_000).await;
    let mut side = selection("fast");
    side.required_capabilities.clear();
    let defaults = super::super::HubDefaultSelections {
        main: Some(selection("deep")),
        side_chat: Some(side.clone()),
        approve: Some(side),
    };
    *server.state.catalog_override.lock().unwrap() = json!({
        "team_default_model_id": "deep", "team_default_side_model_id": "fast", "team_default_approve_model_id": "fast",
        "default_selections": defaults,
    });
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let manual = connect_service(&service, &server).await;
    assert_eq!(
        manual
            .recommended_main_selection
            .unwrap()
            .preferred_model_id,
        "deep"
    );
    assert_eq!(
        manual
            .recommended_side_chat_selection
            .unwrap()
            .preferred_model_id,
        "fast"
    );
    assert_eq!(
        manual
            .recommended_approve_selection
            .unwrap()
            .preferred_model_id,
        "fast"
    );
    assert!(manual.approve_review.is_none());
    let http = crate::device_network::ManagedHubHttp::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
    );
    let connected = service
        .connect_device(&server.endpoint, http, true, None)
        .await
        .unwrap();
    assert_eq!(
        connected
            .main_review
            .as_ref()
            .unwrap()
            .selection
            .preferred_model_id,
        "deep"
    );
    assert_eq!(
        connected
            .side_chat_review
            .as_ref()
            .unwrap()
            .selection
            .preferred_model_id,
        "fast"
    );
    let approved = connected;
    assert_eq!(
        approved
            .approve_review
            .as_ref()
            .unwrap()
            .selection
            .preferred_model_id,
        "fast"
    );
    assert!(
        approved
            .approve_review
            .as_ref()
            .unwrap()
            .selection
            .required_capabilities
            .is_empty()
    );
    assert!(approved.approve_uses_default);
    assert_eq!(
        approved.approve_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert!(approved.main_uses_default && approved.side_chat_uses_default);
    let mut current = approved;
    for (context, model) in [
        (HubReviewContext::Main, "fast"),
        (HubReviewContext::SideChat, "deep"),
        (HubReviewContext::Approve, "deep"),
    ] {
        current = save(&service, &current, context, model).await.unwrap();
    }
    let saved = store(&temp).load().unwrap();
    service.shutdown().await;
    let reopened = HubConnection::new(store(&temp));
    let http = crate::device_network::ManagedHubHttp::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
    );
    let reconnected = reopened
        .connect_device(&server.endpoint, http, true, None)
        .await
        .unwrap();
    assert_eq!(reconnected.main_review, saved.main_review);
    assert_eq!(reconnected.side_chat_review, saved.side_chat_review);
    assert_eq!(reconnected.approve_review, saved.approve_review);
    assert!(!reconnected.main_uses_default);
    assert!(!reconnected.side_chat_uses_default);
    assert!(!reconnected.approve_uses_default);
    reopened.shutdown().await;
}

#[tokio::test]
async fn approve_routes_use_the_captured_model_and_own_child_heartbeat_cleanup() {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let approved = save(&service, &main, HubReviewContext::Approve, "fast")
        .await
        .unwrap();
    let enabled = enable(&service, approved, HubReviewContext::Main).await;
    enable(&service, enabled, HubReviewContext::Approve).await;
    let parent_cancel = CancellationToken::new();
    let parent = service
        .begin_turn(HubReviewContext::Main, parent_cancel.clone())
        .unwrap()
        .unwrap();
    assert!(parent.approve_configured());
    let child = parent.fork_delegated(CancellationToken::new()).unwrap();
    let child_guard = child.execution_guard();
    let review_cancel = CancellationToken::new();
    let review = parent
        .begin_approve_review(review_cancel.clone())
        .unwrap()
        .unwrap();
    let review_guard = review.execution_guard();
    let child_review = child
        .begin_approve_review(CancellationToken::new())
        .unwrap()
        .unwrap();
    let child_review_guard = child_review.execution_guard();
    assert_eq!(review.logical_model(), "fast");
    assert_eq!(child_review.logical_model(), "fast");
    assert!(
        !review
            .runtime_config(&crate::config::ResolvedConfig::default())
            .model
            .supports_tools
    );
    assert!(service.projection_now().active_approve.is_some());
    *server.state.prepare_response.lock().unwrap() = grant(&server, "fast");
    for route in [&review, &child_review] {
        let mut output = Output::default();
        route
            .client()
            .stream_chat(route_request(), CancellationToken::new(), &mut output)
            .await
            .unwrap();
        assert_eq!(output.text, "Hub response");
        assert_eq!(output.prepared[0].provider_target().model(), "fast");
        assert!(output.prepared[0].tools.is_empty());
    }
    let prepares = server.state.prepares.lock().unwrap().clone();
    assert_eq!(prepares.len(), 2);
    assert_ne!(prepares[0]["turn_id"], prepares[1]["turn_id"]);
    for prepared in prepares {
        assert_eq!(prepared["context"], "approve");
        assert_eq!(prepared["purpose"], "delegated");
        assert_eq!(
            prepared["delegated_selection"]["preferred_model_id"],
            "fast"
        );
    }
    until(|| {
        server
            .state
            .heartbeat_turns
            .lock()
            .unwrap()
            .last()
            .is_some_and(|turns| {
                turns.as_array().is_some_and(|turns| {
                    turns
                        .iter()
                        .filter(|turn| turn["context"] == "approve" && turn["delegated"] == true)
                        .count()
                        == 2
                })
            })
    })
    .await;
    review_cancel.cancel();
    review_guard.finish().await;
    assert!(!parent_cancel.is_cancelled());
    assert!(service.projection_now().active_main.is_some());
    assert!(service.projection_now().active_approve.is_some());
    child_review_guard.finish().await;
    child_guard.finish().await;
    parent.finish().await;
    assert!(!service.has_active_turns());
    assert!(service.projection_now().active_approve.is_none());
    let closes = server.state.closes.lock().unwrap();
    assert_eq!(
        closes
            .iter()
            .filter(|close| close["context"] == "approve")
            .count(),
        2
    );
    assert!(
        closes
            .iter()
            .filter(|close| close["context"] == "approve")
            .all(|close| close["delegated"] == true)
    );
    drop(closes);
    service.shutdown().await;
}

#[tokio::test]
async fn approve_capacity_does_not_consume_the_existing_delegated_agent_capacity() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let approved = save(&service, &main, HubReviewContext::Approve, "fast")
        .await
        .unwrap();
    let enabled = enable(&service, approved, HubReviewContext::Main).await;
    enable(&service, enabled, HubReviewContext::Approve).await;
    let parent = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    let mut routes = Vec::new();
    for _ in 0..14 {
        routes.push(parent.fork_delegated(CancellationToken::new()).unwrap());
    }
    for _ in 0..15 {
        routes.push(
            parent
                .begin_approve_review(CancellationToken::new())
                .unwrap()
                .unwrap(),
        );
    }
    assert_eq!(
        parent.fork_delegated(CancellationToken::new()).unwrap_err(),
        HubError::RouteBusy
    );
    assert_eq!(
        parent
            .begin_approve_review(CancellationToken::new())
            .unwrap_err(),
        HubError::RouteBusy
    );
    for route in routes {
        route.finish().await;
    }
    parent.finish().await;
    assert!(!service.has_active_turns());
    service.shutdown().await;
}

#[tokio::test]
async fn approve_unconfigured_and_later_saved_choices_do_not_rewrite_a_main_snapshot() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, main, HubReviewContext::Main).await;
    let inherited = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    assert!(!inherited.approve_configured());
    assert!(
        inherited
            .begin_approve_review(CancellationToken::new())
            .unwrap()
            .is_none()
    );
    let approved = save(
        &service,
        &service.projection_now(),
        HubReviewContext::Approve,
        "fast",
    )
    .await
    .unwrap();
    enable(&service, approved, HubReviewContext::Approve).await;
    assert!(!inherited.approve_configured());
    assert!(
        inherited
            .begin_approve_review(CancellationToken::new())
            .unwrap()
            .is_none()
    );
    inherited.finish().await;
    let captured = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    assert!(captured.approve_configured());
    save(
        &service,
        &service.projection_now(),
        HubReviewContext::Approve,
        "deep",
    )
    .await
    .unwrap();
    assert_eq!(
        captured
            .begin_approve_review(CancellationToken::new())
            .unwrap_err(),
        HubError::ReviewRequired
    );
    let child = captured.fork_delegated(CancellationToken::new()).unwrap();
    assert_eq!(
        child
            .begin_approve_review(CancellationToken::new())
            .unwrap_err(),
        HubError::ReviewRequired
    );
    child.finish().await;
    captured.finish().await;
    assert!(server.state.prepares.lock().unwrap().is_empty());
    service.shutdown().await;
}

#[tokio::test]
async fn approve_review_rejection_keeps_default_main_admission_and_never_falls_back() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let approved = save(&service, &main, HubReviewContext::Approve, "fast")
        .await
        .unwrap();
    let enabled = enable(&service, approved, HubReviewContext::Main).await;
    enable(&service, enabled, HubReviewContext::Approve).await;
    server.state.reject_review.store(true, Ordering::SeqCst);
    assert_eq!(
        save(
            &service,
            &service.projection_now(),
            HubReviewContext::Approve,
            "fast"
        )
        .await
        .unwrap_err(),
        HubError::ReviewRequired
    );
    let current = service.projection_now();
    assert_eq!(current.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        current.approve_confirmation,
        HubReviewConfirmation::Unconfirmed
    );
    let main = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    assert!(main.approve_configured());
    assert_eq!(
        main.begin_approve_review(CancellationToken::new())
            .unwrap_err(),
        HubError::ReviewRequired
    );
    assert!(server.state.prepares.lock().unwrap().is_empty());
    main.finish().await;
    service.shutdown().await;
}

#[tokio::test]
async fn worker_captures_explicit_approve_and_legacy_settings_keep_main_guardian() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let service = HubConnection::new(persisted.clone());
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let legacy = persisted.load().unwrap();
    save(&service, &main, HubReviewContext::Approve, "fast")
        .await
        .unwrap();
    let explicit = persisted.load().unwrap();
    assert_eq!(explicit.schema_version, 5);
    for (settings, independent) in [(legacy, false), (explicit.clone(), true)] {
        let http = crate::device_network::ManagedHubHttp::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
        );
        let route = HubConnection::device_worker_route_with_settings(
            &server.endpoint,
            http,
            Some(settings),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(route.approve_configured(), independent);
        let review = route
            .begin_approve_review(CancellationToken::new())
            .unwrap();
        assert_eq!(review.is_some(), independent);
        if let Some(review) = review {
            assert_eq!(review.logical_model(), "fast");
            review.finish().await;
        }
        route.finish().await;
    }
    let mut pending = explicit;
    pending.approve_catalog_baseline = None;
    let http = crate::device_network::ManagedHubHttp::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
    );
    let route = HubConnection::device_worker_route_with_settings(
        &server.endpoint,
        http,
        Some(pending),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(route.logical_model(), "deep");
    assert_eq!(
        route
            .begin_approve_review(CancellationToken::new())
            .unwrap_err(),
        HubError::ReviewRequired
    );
    route.finish().await;
    service.shutdown().await;
}

fn route_request() -> crate::llm::ChatRequest {
    use crate::config::{
        ProviderDeadlines, ProviderProfile, ProviderReasoningCapability, ProviderTarget,
    };
    use crate::llm::{ChatRequest, ModelCapabilities, ModelMessage, ModelProfile};
    let provider = ProviderTarget::new(
        "http://127.0.0.1:9/v1",
        "direct-must-not-run",
        ProviderProfile::OpenAiResponses,
        ProviderDeadlines {
            request_timeout_ms: 2000,
            connect_timeout_ms: 1000,
            max_connect_retries: 2,
        },
    )
    .unwrap();
    let mut request = ChatRequest::new(
        provider,
        ModelProfile {
            name: "direct-must-not-run".into(),
            context_window: 8192,
            max_output_tokens: 1024,
            provider_profile: ProviderProfile::OpenAiResponses,
            capabilities: ModelCapabilities {
                supports_tools: false,
                supports_reasoning: false,
                supports_images: false,
            },
        },
        "Keep the user's system instruction".into(),
        vec![ModelMessage::User {
            content: "question".into(),
        }],
        Vec::new(),
        None,
        ProviderReasoningCapability::Unsupported,
        [("x-direct-secret".into(), "private".into())].into(),
    );
    request.replace_api_key(Some("direct-private-key".into()));
    request
}

#[derive(Default)]
struct Output {
    text: String,
    phases: Vec<crate::llm::ProviderPhaseEvent>,
    prepared: Vec<crate::llm::ChatRequest>,
}
impl crate::llm::LlmEventSink for Output {
    fn request_prepared(
        &mut self,
        request: &crate::llm::ChatRequest,
        _public_endpoint: &str,
    ) -> Result<(), crate::error::LlmError> {
        self.prepared.push(request.clone());
        Ok(())
    }
    fn push(&mut self, event: crate::llm::LlmEvent) -> Result<(), crate::error::LlmError> {
        if let crate::llm::LlmEvent::TextDelta(text) = event {
            self.text.push_str(&text);
        }
        Ok(())
    }
    fn provider_phase(
        &mut self,
        event: crate::llm::ProviderPhaseEvent,
    ) -> Result<(), crate::error::LlmError> {
        self.phases.push(event);
        Ok(())
    }
}

fn grant(server: &Server, model: &str) -> Value {
    json!({"state":"ready","lease_id":"lease-1","permit_id":"permit-1","logical_model_id":model,
        "gateway_base_url":format!("{}/r/permit-1/v1",server.endpoint),"request_token":"request-token-01234567890123456789",
        "expires_at_ms":"9999999999999","provider_profile":"openai_compatible_chat","provider_api_mode":"chat_completions"})
}

#[tokio::test]
async fn cancelling_a_slow_finish_releases_exact_local_scope_and_keeps_the_wire_close_owned() {
    for delegated in [false, true] {
        let server = Server::start(60_000).await;
        let temp = tempfile::tempdir().unwrap();
        let service = HubConnection::new(store(&temp));
        let connected = connect_service(&service, &server).await;
        let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
            .await
            .unwrap();
        enable(&service, reviewed, HubReviewContext::Main).await;
        let parent = service
            .begin_turn(HubReviewContext::Main, CancellationToken::new())
            .unwrap()
            .unwrap();
        let child = parent.fork_delegated(CancellationToken::new()).unwrap();
        let sibling = parent.fork_delegated(CancellationToken::new()).unwrap();
        let finishing = if delegated {
            child.clone()
        } else {
            parent.clone()
        };
        let guard = finishing.execution_guard();
        server.state.block_close.store(true, Ordering::SeqCst);
        let waiter = tokio::spawn(async move {
            guard.finish().await;
        });
        tokio::time::timeout(
            Duration::from_secs(2),
            server.state.close_started.notified(),
        )
        .await
        .unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        {
            let state = service.inner.state.lock().unwrap();
            assert_eq!(state.delegated_active.len(), if delegated { 1 } else { 2 });
            assert_eq!(
                state.active[HubReviewContext::Main.index()].is_some(),
                delegated
            );
        }
        let next = if !delegated {
            Some(
                service
                    .begin_turn(HubReviewContext::Main, CancellationToken::new())
                    .unwrap()
                    .unwrap(),
            )
        } else {
            None
        };
        server.state.block_close.store(false, Ordering::SeqCst);
        server.state.close_gate.add_permits(1);
        until(|| server.state.closes_completed.load(Ordering::SeqCst) == 1).await;
        assert_eq!(
            server.state.closes.lock().unwrap().len(),
            1,
            "close has one wire owner despite caller abort"
        );
        assert!(
            service.projection_now().active_main.is_some(),
            "delayed close cannot clear another root"
        );
        if let Some(next) = next {
            next.finish().await;
        }
        parent.finish().await;
        child.finish().await;
        sibling.finish().await;
        assert!(
            service
                .inner
                .state
                .lock()
                .unwrap()
                .delegated_active
                .is_empty()
        );
        service.shutdown().await;
    }
}

#[tokio::test]
async fn delegated_routes_survive_parent_finish_with_independent_heartbeat_permits_and_cancel() {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    let parent_cancel = CancellationToken::new();
    let parent = service
        .begin_turn(HubReviewContext::Main, parent_cancel.clone())
        .unwrap()
        .unwrap();
    let child_cancel = CancellationToken::new();
    let child = parent.fork_delegated(child_cancel.clone()).unwrap();
    let child_guard = child.execution_guard();
    parent.finish().await;
    assert!(service.projection_now().active_main.is_none());
    assert!(service.has_active_turns(), "the child still owns its route");
    let next = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    let sibling = parent.fork_delegated(CancellationToken::new()).unwrap();
    let sibling_guard = sibling.execution_guard();
    let mut child_output = Output::default();
    let mut sibling_output = Output::default();
    let child_client = child.client();
    let sibling_client = sibling.client();
    let (child_result, sibling_result) = tokio::join!(
        child_client.stream_chat(route_request(), child_cancel.clone(), &mut child_output),
        sibling_client.stream_chat(
            route_request(),
            CancellationToken::new(),
            &mut sibling_output
        ),
    );
    child_result.unwrap();
    sibling_result.unwrap();
    assert_eq!(child_output.text, "Hub response");
    assert_eq!(sibling_output.text, "Hub response");
    let requests = server.state.prepares.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0]["turn_id"], requests[1]["turn_id"]);
    assert_ne!(requests[0]["request_id"], requests[1]["request_id"]);
    for request in &requests {
        assert_eq!(request["purpose"], "delegated");
        assert_eq!(request["context"], "main");
        assert_eq!(request["delegated_selection"]["preferred_model_id"], "deep");
    }
    until(|| {
        server
            .state
            .heartbeat_turns
            .lock()
            .unwrap()
            .last()
            .is_some_and(|value| {
                value.as_array().is_some_and(|turns| {
                    turns
                        .iter()
                        .filter(|turn| turn["delegated"] == true)
                        .count()
                        == 2
                })
            })
    })
    .await;
    child_cancel.cancel();
    child_guard.finish().await;
    assert!(!parent_cancel.is_cancelled());
    assert!(
        service.projection_now().active_main.is_some(),
        "child completion does not clear the next root"
    );
    sibling
        .client()
        .stream_chat(
            route_request(),
            CancellationToken::new(),
            &mut Output::default(),
        )
        .await
        .unwrap();
    let child_close = server.state.closes.lock().unwrap().last().unwrap().clone();
    assert_eq!(child_close["delegated"], true);
    assert_eq!(child_close["path"], "/v1/turns/cancel");
    next.finish().await;
    sibling_guard.finish().await;
    assert!(!service.has_active_turns());
    until(|| server.state.heartbeat_turns.lock().unwrap().last() == Some(&json!([]))).await;
    assert_eq!(server.state.registrations.load(Ordering::SeqCst), 1);
    service.shutdown().await;
}

#[tokio::test]
async fn delegated_routes_reject_legacy_hubs_and_changed_review_and_abort_on_disconnect() {
    let server = Server::start(60_000).await;
    server
        .state
        .supports_delegated
        .store(false, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let parent = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(
        parent.fork_delegated(CancellationToken::new()).unwrap_err(),
        HubError::DelegatedExecutionUnsupported
    );
    parent.finish().await;
    server
        .state
        .supports_delegated
        .store(true, Ordering::SeqCst);
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let parent = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    parent.finish().await;
    let changed = save(
        &service,
        &service.projection_now(),
        HubReviewContext::Main,
        "fast",
    )
    .await
    .unwrap();
    assert_eq!(
        parent.fork_delegated(CancellationToken::new()).unwrap_err(),
        HubError::ReviewRequired
    );
    let reviewed = save(&service, &changed, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let child = parent.fork_delegated(CancellationToken::new()).unwrap();
    let guard = child.execution_guard();
    *server.state.prepare_response.lock().unwrap() =
        json!({"state":"waiting","reason":"busy","retry_after_ms":100});
    let child_client = child.client();
    let mut output = Output::default();
    let operation =
        child_client.stream_chat(route_request(), CancellationToken::new(), &mut output);
    let disconnect = async {
        until(|| !server.state.prepares.lock().unwrap().is_empty()).await;
        service.shutdown().await;
    };
    let (result, _) = tokio::join!(operation, disconnect);
    assert!(result.is_err());
    drop(guard);
    assert!(
        service
            .inner
            .state
            .lock()
            .unwrap()
            .delegated_active
            .is_empty()
    );
    assert!(server.state.gateway_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn heartbeat_reports_current_main_and_side_owners_and_drops_cancelled_or_finished_turns() {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let side = save(&service, &main, HubReviewContext::SideChat, "deep")
        .await
        .unwrap();
    let enabled = enable(&service, side, HubReviewContext::Main).await;
    enable(&service, enabled, HubReviewContext::SideChat).await;
    let main_cancel = CancellationToken::new();
    let main = service
        .begin_turn(HubReviewContext::Main, main_cancel.clone())
        .unwrap()
        .unwrap();
    let side = service
        .begin_turn(HubReviewContext::SideChat, CancellationToken::new())
        .unwrap()
        .unwrap();
    until(|| {
        server
            .state
            .heartbeat_turns
            .lock()
            .unwrap()
            .last()
            .is_some_and(|value| value.as_array().is_some_and(|turns| turns.len() == 2))
    })
    .await;
    let both = server
        .state
        .heartbeat_turns
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(both[0]["context"], "main");
    assert_eq!(both[1]["context"], "side_chat");
    assert_ne!(both[0]["turn_id"], both[1]["turn_id"]);
    main_cancel.cancel();
    until(|| {
        server
            .state
            .heartbeat_turns
            .lock()
            .unwrap()
            .last()
            .is_some_and(|value| value == &json!([both[1].clone()]))
    })
    .await;
    main.finish().await;
    side.finish().await;
    until(|| {
        server
            .state
            .heartbeat_turns
            .lock()
            .unwrap()
            .last()
            .is_some_and(|value| value == &json!([]))
    })
    .await;
    assert!(server.state.prepares.lock().unwrap().is_empty());
}

#[tokio::test]
async fn hub_limits_follow_selectable_hosts_and_preserve_manual_windows() {
    use crate::config::{
        ContextWindowSource, DEFAULT_MODEL_CONTEXT_WINDOW as fallback, ResolvedConfig,
    };
    let large = fallback + 21;
    let small = fallback / 2;
    for (windows, policy, expected) in [
        (
            json!({"fast":{"minimum":large,"has_unknown":false},"deep":{"minimum":small,"has_unknown":false}}),
            HubWaitPolicy::WaitForPreferred,
            large,
        ),
        (
            json!({"fast":{"minimum":large,"has_unknown":false},"deep":{"minimum":small,"has_unknown":false}}),
            HubWaitPolicy::AllowSelectedFallback,
            small,
        ),
        (
            json!({"fast":{"minimum":large,"has_unknown":true}}),
            HubWaitPolicy::WaitForPreferred,
            fallback,
        ),
        (
            json!({"fast":{"minimum":small,"has_unknown":true}}),
            HubWaitPolicy::WaitForPreferred,
            small,
        ),
        (
            json!({"fast":{"minimum":large,"has_unknown":false}}),
            HubWaitPolicy::AllowSelectedFallback,
            fallback,
        ),
        (Value::Null, HubWaitPolicy::WaitForPreferred, fallback),
    ] {
        let server = Server::start(60_000).await;
        if !windows.is_null() {
            *server.state.catalog_override.lock().unwrap() = json!({"context_windows":windows});
        }
        let temp = tempfile::tempdir().unwrap();
        let service = HubConnection::new(store(&temp));
        let connected = connect_service(&service, &server).await;
        let mut chosen = selection("fast");
        chosen.allowed_model_ids.insert("deep".into());
        chosen.wait_policy = policy;
        let reviewed = service
            .save_review(
                HubReviewContext::Main,
                chosen,
                connected.hub_id.unwrap(),
                connected.catalog.unwrap().revision,
                connected.settings_revision,
                connected.connection_generation,
            )
            .await
            .unwrap();
        enable(&service, reviewed, HubReviewContext::Main).await;
        let route = service
            .begin_turn(HubReviewContext::Main, CancellationToken::new())
            .unwrap()
            .unwrap();
        let view = service.projection().await;
        let mut direct = ResolvedConfig::default();
        assert_eq!(route.runtime_config(&direct).model.context_window, expected);
        assert_eq!(view.main_context_limit(&direct), expected);
        direct.model.window_source = ContextWindowSource::Host;
        direct.model.context_window = large + 5;
        assert_eq!(route.runtime_config(&direct).model.context_window, expected);
        assert_eq!(view.main_context_limit(&direct), expected);
        direct.model.window_source = ContextWindowSource::Configured;
        assert_eq!(view.main_context_limit(&direct), large + 5);
        assert_eq!(
            route.runtime_config(&direct).model.context_window,
            large + 5
        );
        route.finish().await;
        service.shutdown().await;
    }
}

#[tokio::test]
async fn runtime_envelope_uses_only_selectable_models() {
    let preferred_prompt = "Use the preferred model's instructions.";
    let fallback_prompt = "Fallback instructions. ".repeat(200).trim_end().to_string();
    for (wait_policy, required, expected_tools, expected_prompt, allocated) in [
        (
            HubWaitPolicy::WaitForPreferred,
            "chat",
            true,
            preferred_prompt,
            "fast",
        ),
        (
            HubWaitPolicy::AllowSelectedFallback,
            "tools",
            true,
            preferred_prompt,
            "fast",
        ),
        (
            HubWaitPolicy::AllowSelectedFallback,
            "chat",
            false,
            fallback_prompt.as_str(),
            "deep",
        ),
    ] {
        let server = Server::start(60_000).await;
        *server.state.catalog_override.lock().unwrap() = json!({"models":[
            {"id":"fast","label":"Fast","capabilities":["chat","tools","vision"],"system_prompt":preferred_prompt},
            {"id":"deep","label":"Deep","capabilities":["chat"],"system_prompt":fallback_prompt},
            {"id":"unselected","label":"Other","capabilities":["chat"],"system_prompt":"x".repeat(16000)}
        ]});
        let temp = tempfile::tempdir().unwrap();
        let service = HubConnection::new(store(&temp));
        let connected = connect_service(&service, &server).await;
        let mut chosen = selection("fast");
        chosen.allowed_model_ids.insert("deep".into());
        chosen.required_capabilities = [required.to_string()].into();
        chosen.wait_policy = wait_policy;
        let reviewed = service
            .save_review(
                HubReviewContext::Main,
                chosen,
                connected.hub_id.unwrap(),
                connected.catalog.unwrap().revision,
                connected.settings_revision,
                connected.connection_generation,
            )
            .await
            .unwrap();
        enable(&service, reviewed, HubReviewContext::Main).await;
        let route = service
            .begin_turn(HubReviewContext::Main, CancellationToken::new())
            .unwrap()
            .unwrap();
        let runtime = route.runtime_config(&crate::config::ResolvedConfig::default());
        let expected_reservation = crate::context::context_window::estimate_text_tokens(
            &crate::system_prompt::hub_model_system_prompt_section(expected_prompt),
        );
        assert_eq!(
            (
                runtime.model.supports_tools,
                runtime.model.supports_images,
                route.model_system_prompt_reservation()
            ),
            (expected_tools, expected_tools, expected_reservation),
            "unreachable models must not alter the advertised envelope or its budget"
        );
        *server.state.prepare_response.lock().unwrap() = grant(&server, allocated);
        let mut request = route_request();
        let baseline = crate::context::ContextWindowTokenStatus::for_request(&request, 0)
            .active_context_tokens;
        request.model.context_window = baseline + expected_reservation as u32 + 1;
        let mut output = Output::default();
        route
            .client()
            .stream_chat(request, CancellationToken::new(), &mut output)
            .await
            .expect("the reachable model prompt fits the request budget");
        assert_eq!(output.prepared.len(), 1);
        assert_eq!(output.prepared[0].model.name, allocated);
        assert_eq!(
            output.prepared[0]
                .system_prompt
                .matches("## Hub model system prompt")
                .count(),
            1
        );
        assert!(output.prepared[0].system_prompt.ends_with(expected_prompt));
        route.finish().await;
        service.shutdown().await;
    }
}

#[tokio::test]
async fn actual_model_prompt_is_reviewed_reserved_and_composed_once_for_main_child_and_side() {
    let server = Server::start(60_000).await;
    *server.state.catalog_override.lock().unwrap() = json!({"models":[
        {"id":"fast","label":"Fast","capabilities":["chat"],"system_prompt":"Preferred model only"},
        {"id":"deep","label":"Deep","capabilities":["chat"],"system_prompt":"日本語で回答してください。\n固有名詞を保持してください。"}
    ]});
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let mut fallback = selection("fast");
    fallback.allowed_model_ids.insert("deep".into());
    fallback.wait_policy = HubWaitPolicy::AllowSelectedFallback;
    let reviewed = service
        .save_review(
            HubReviewContext::Main,
            fallback,
            connected.hub_id.clone().unwrap(),
            connected.catalog.as_ref().unwrap().revision,
            connected.settings_revision,
            connected.connection_generation,
        )
        .await
        .unwrap();
    let side = save(&service, &reviewed, HubReviewContext::SideChat, "deep")
        .await
        .unwrap();
    let main = enable(&service, side, HubReviewContext::Main).await;
    enable(&service, main, HubReviewContext::SideChat).await;
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    let parent = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    let child = parent.fork_delegated(CancellationToken::new()).unwrap();
    let side = service
        .begin_turn(HubReviewContext::SideChat, CancellationToken::new())
        .unwrap()
        .unwrap();
    let mut output = Output::default();
    for route in [&parent, &child, &side] {
        let client = route.client();
        let mut template = route_request();
        let baseline = crate::context::ContextWindowTokenStatus::for_request(&template, 0)
            .active_context_tokens;
        template.pending_system_prompt_tokens = client.pending_system_prompt_tokens();
        let reserved = template.pending_system_prompt_tokens.unwrap();
        assert!(reserved > 0);
        assert_eq!(
            crate::context::ContextWindowTokenStatus::for_request(&template, 0)
                .active_context_tokens,
            baseline + reserved as u32
        );
        // Each request, including a compaction-style clone, starts from the uncomposed template.
        for _ in 0..2 {
            client
                .stream_chat(template.clone(), CancellationToken::new(), &mut output)
                .await
                .unwrap();
        }
        assert!(!template.system_prompt.contains("Hub model system prompt"));
    }
    assert_eq!(output.prepared.len(), 6);
    for request in &output.prepared {
        assert_eq!(request.model.name, "deep");
        assert!(request.pending_system_prompt_tokens.is_none());
        assert!(
            request
                .system_prompt
                .starts_with("Keep the user's system instruction")
        );
        assert_eq!(
            request
                .system_prompt
                .matches("## Hub model system prompt")
                .count(),
            1
        );
        assert!(
            request
                .system_prompt
                .ends_with("日本語で回答してください。\n固有名詞を保持してください。")
        );
        assert!(!request.system_prompt.contains("Preferred model only"));
        assert!(
            crate::llm::request_diagnostics::http_request_wire_diagnostic(request)
                .unwrap()
                .serialized_body_bytes
                > 0
        );
    }
    assert!(
        server
            .state
            .prepares
            .lock()
            .unwrap()
            .iter()
            .all(|body| body["supports_model_system_prompt"] == true)
    );
    assert_eq!(
        store(&temp)
            .load()
            .unwrap()
            .main_catalog_baseline
            .unwrap()
            .models[1]
            .system_prompt,
        "日本語で回答してください。\n固有名詞を保持してください。"
    );
    parent.finish().await;
    child.finish().await;
    side.finish().await;
    service.shutdown().await;
}

#[tokio::test]
async fn model_prompt_overflow_fails_before_allocation_and_final_wire_limit_releases_permit() {
    for wire_limit in [false, true] {
        let server = Server::start(60_000).await;
        *server.state.catalog_override.lock().unwrap() = json!({"models":[
            {"id":"deep","label":"Deep","capabilities":["chat"],"system_prompt":"日本語".repeat(100)}
        ]});
        let temp = tempfile::tempdir().unwrap();
        let service = HubConnection::new(store(&temp));
        let connected = connect_service(&service, &server).await;
        let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
            .await
            .unwrap();
        enable(&service, reviewed, HubReviewContext::Main).await;
        *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
        let route = service
            .begin_turn(HubReviewContext::Main, CancellationToken::new())
            .unwrap()
            .unwrap();
        let mut request = route_request();
        if wire_limit {
            let mut provider = request.provider_target().clone();
            let mut limits = provider.request_limits();
            limits.max_serialized_body_bytes = 600;
            provider.replace_request_limits(limits);
            request.replace_provider_target(provider);
        } else {
            request.model.context_window = 64;
        }
        let error = route
            .client()
            .stream_chat(request, CancellationToken::new(), &mut Output::default())
            .await
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert!(server.state.gateway_requests.lock().unwrap().is_empty());
        assert_eq!(
            server.state.prepares.lock().unwrap().len(),
            usize::from(wire_limit)
        );
        if wire_limit {
            assert_eq!(server.state.closes.lock().unwrap().len(), 1);
            assert!(service.projection_now().active_main.is_none());
        }
        route.finish().await;
        service.shutdown().await;
    }
}

#[tokio::test]
async fn hub_turns_use_fresh_grants_without_direct_credentials_or_ephemeral_diagnostics() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let enabled = enable(&service, reviewed, HubReviewContext::Main).await;
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    let cancel = CancellationToken::new();
    let route = service
        .begin_turn(HubReviewContext::Main, cancel.clone())
        .unwrap()
        .unwrap();
    assert_eq!(
        service
            .begin_turn(HubReviewContext::Main, cancel.clone())
            .unwrap_err(),
        HubError::RouteBusy
    );
    assert_eq!(
        service
            .set_route_mode(
                HubReviewContext::Main,
                HubRouteMode::Direct,
                enabled.settings_revision.clone(),
                enabled.connection_generation.clone()
            )
            .await
            .unwrap_err(),
        HubError::RouteBusy
    );
    let mut output = Output::default();
    let client = route.client();
    for _ in 0..2 {
        client
            .stream_chat(route_request(), cancel.clone(), &mut output)
            .await
            .unwrap();
    }
    assert_eq!(output.text, "Hub responseHub response");
    assert_eq!(route.metrics_model(), "deep");
    assert!(
        output
            .phases
            .iter()
            .all(|event| event.endpoint == enabled.endpoint)
    );
    let projection = service.projection_now();
    assert_eq!(
        projection.active_main.unwrap().logical_model_id.as_deref(),
        Some("deep")
    );
    let requests = server.state.prepares.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["turn_id"], requests[1]["turn_id"]);
    assert_ne!(requests[0]["request_id"], requests[1]["request_id"]);
    for (body, bearer, direct_header) in server.state.gateway_requests.lock().unwrap().iter() {
        assert_eq!(body["model"], "deep");
        assert!(!direct_header);
        assert_eq!(bearer, "Bearer request-token-01234567890123456789");
        assert!(
            body["messages"]
                .to_string()
                .contains("Keep the user's system instruction")
        );
    }
    let durable = std::fs::read_to_string(temp.path().join("hub-settings.json")).unwrap();
    for secret in [
        "request-token",
        "permit-1",
        "direct-private",
        "client-token",
    ] {
        assert!(!durable.contains(secret));
    }
    route.finish().await;
    assert!(service.projection_now().active_main.is_none());
    assert_eq!(server.state.closes.lock().unwrap().len(), 1);
    service.shutdown().await;
}

#[tokio::test]
async fn hub_chat_continuation_follows_the_prepared_lease_and_actual_model_across_permits() {
    use crate::llm::{ModelMessage, ModelToolCall, ToolSchema};

    const PRIVATE: &str = "private-hub-continuation-canary";
    let server = Server::start(60_000).await;
    *server.state.catalog_override.lock().unwrap() = json!({"models":[
        {"id":"deep","label":"Deep","capabilities":["chat","tools"]},
        {"id":"fast","label":"Fast","capabilities":["chat","tools"]}
    ]});
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let mut chosen = selection("deep");
    chosen.allowed_model_ids.insert("fast".into());
    chosen.required_capabilities.insert("tools".into());
    chosen.wait_policy = HubWaitPolicy::AllowSelectedFallback;
    let reviewed = service
        .save_review(
            HubReviewContext::Main,
            chosen,
            connected.hub_id.unwrap(),
            connected.catalog.unwrap().revision,
            connected.settings_revision,
            connected.connection_generation,
        )
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let route = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    let client = route.client();
    let mut template = route_request();
    template.model.capabilities.supports_tools = true;
    template.tools = vec![ToolSchema {
        name: "read".into(),
        description: "Read a file.".into(),
        input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
    }];
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    *server.state.chat_stream.lock().unwrap() = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":{
            "reasoning_content":PRIVATE,
            "tool_calls":[{"index":0,"id":"call-read","type":"function","function":{
                "name":"read","arguments":"{\"path\":\"task.md\"}"
            }}]
        },"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})
    );
    let summary = client
        .stream_chat(
            template.clone(),
            CancellationToken::new(),
            &mut Output::default(),
        )
        .await
        .unwrap();
    assert!(!format!("{summary:?}").contains(PRIVATE));
    assert!(!serde_json::to_string(&summary).unwrap().contains(PRIVATE));
    let continuation = summary.continuation.expect("successful tool continuation");
    let mut followup = template;
    followup.messages.extend([
        ModelMessage::AssistantToolCalls {
            content: None,
            tool_calls: vec![ModelToolCall {
                call_id: "call-read".into(),
                tool_name: "read".into(),
                arguments_json: "{\"path\":\"task.md\"}".into(),
            }],
            continuation: Some(continuation),
        },
        ModelMessage::Tool {
            call_id: "call-read".into(),
            tool_name: "read".into(),
            result: "observed task".into(),
            metadata: json!({}),
        },
    ]);
    *server.state.chat_stream.lock().unwrap() = CHAT_REPLY.into();
    for (index, lease, model, retained) in [
        (2, "lease-1", "deep", true),
        (3, "lease-2", "deep", false),
        (4, "lease-1", "fast", false),
    ] {
        let permit = format!("permit-{index}");
        let request_token = format!("request-token-01234567890123456789-{index}");
        let mut prepared = grant(&server, model);
        prepared["lease_id"] = json!(lease);
        prepared["permit_id"] = json!(permit);
        prepared["gateway_base_url"] = json!(format!("{}/r/{permit}/v1", server.endpoint));
        prepared["request_token"] = json!(request_token);
        *server.state.prepare_response.lock().unwrap() = prepared;
        client
            .stream_chat(
                followup.clone(),
                CancellationToken::new(),
                &mut Output::default(),
            )
            .await
            .unwrap();
        let requests = server.state.gateway_requests.lock().unwrap();
        let (body, bearer, direct_header) = requests.last().unwrap();
        assert_eq!(body["model"], model);
        assert_eq!(bearer, &format!("Bearer {request_token}"));
        assert!(!direct_header);
        let assistant = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_calls").is_some())
            .unwrap();
        assert_eq!(
            assistant.get("reasoning_content").and_then(Value::as_str),
            retained.then_some(PRIVATE),
            "continuation must follow the lease and actual model, not the changing permit URL"
        );
    }
    assert_eq!(server.state.prepares.lock().unwrap().len(), 4);
    route.finish().await;
    service.shutdown().await;
}

#[tokio::test]
async fn prompt_enhancer_uses_the_reviewed_main_route_without_a_direct_provider() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    let mut direct = crate::config::ResolvedConfig::default();
    direct.model.base_url.clear();
    direct.model.model.clear();
    direct.model.api_key_env = Some("UNCONFIGURED_DIRECT_CREDENTIAL".into());
    direct
        .model
        .extra_headers
        .insert("x-direct-secret".into(), "private".into());
    let cancel = CancellationToken::new();
    let route = service
        .begin_preparation(HubReviewContext::Main, cancel.clone())
        .unwrap()
        .unwrap();
    assert!(service.projection_now().active_side_chat.is_none());
    let config =
        crate::config::ResolvedTurnConfig::from_effective(&route.runtime_config(&direct)).unwrap();
    let result = crate::tui::prompt_enhance::enhance_prompt_with_client(
        &config,
        route.client().as_ref(),
        "clarify this request",
        cancel,
    )
    .await
    .unwrap();
    assert_eq!(result, "Hub response");
    assert!(direct.model.base_url.is_empty());
    assert_eq!(direct.model.extra_headers["x-direct-secret"], "private");
    let prepares = server.state.prepares.lock().unwrap().clone();
    assert_eq!(prepares.len(), 1);
    assert_eq!(prepares[0]["context"], "main");
    assert_eq!(prepares[0]["purpose"], "preparation");
    let requests = server.state.gateway_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0["model"], "deep");
    assert_eq!(requests[0].1, "Bearer request-token-01234567890123456789");
    assert!(!requests[0].2);
    route.finish().await;
    assert!(service.projection_now().active_main.is_none());
    assert_eq!(server.state.closes.lock().unwrap().len(), 1);

    let cancel = CancellationToken::new();
    let route = service
        .begin_preparation(HubReviewContext::Main, cancel.clone())
        .unwrap()
        .unwrap();
    server.state.revision.store(2, Ordering::SeqCst);
    service
        .refresh(service.projection_now().connection_generation)
        .await
        .unwrap();
    let error = crate::tui::prompt_enhance::enhance_prompt_with_client(
        &config,
        route.client().as_ref(),
        "second request",
        cancel,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains(HubError::ReviewRequired.code()));
    assert_eq!(server.state.prepares.lock().unwrap().len(), 1);
    route.finish().await;
    service.shutdown().await;
}

#[tokio::test]
async fn waiting_stop_closes_turn_and_disconnected_direct_switch_preserves_review() {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let both = save(&service, &main, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    let enabled = enable(&service, both, HubReviewContext::Main).await;
    enable(&service, enabled, HubReviewContext::SideChat).await;
    let preparation_cancel = CancellationToken::new();
    let route = service
        .begin_turn(HubReviewContext::Main, preparation_cancel.clone())
        .unwrap()
        .unwrap();
    // RunService replaces the preparation control with the admitted run owner.
    // An individual LLM request must not own that replacement.
    let cancel = CancellationToken::new();
    route.bind_run_control(cancel.clone());
    let main_turn_id = service.projection_now().active_main.unwrap().turn_id;
    let side_cancel = CancellationToken::new();
    let side = service
        .begin_turn(HubReviewContext::SideChat, side_cancel.clone())
        .unwrap()
        .unwrap();
    let side_turn_id = service.projection_now().active_side_chat.unwrap().turn_id;
    let client = route.client();
    let mut output = Output::default();
    let result = client.stream_chat(route_request(), cancel.child_token(), &mut output);
    let stop = async {
        until(|| {
            server
                .state
                .activities
                .lock()
                .unwrap()
                .iter()
                .any(|activity| activity == "waiting")
        })
        .await;
        cancel.cancel();
    };
    let (result, _) = tokio::join!(result, stop);
    assert!(result.is_err());
    assert!(server.state.gateway_requests.lock().unwrap().is_empty());
    assert!(!preparation_cancel.is_cancelled());
    assert!(!side_cancel.is_cancelled());
    route.finish().await;
    assert_eq!(
        service.projection_now().active_side_chat.unwrap().turn_id,
        side_turn_id
    );
    assert!(service.projection_now().active_main.is_none());
    {
        let closes = server.state.closes.lock().unwrap();
        assert_eq!(closes.len(), 1);
        assert!(closes.iter().any(|close| {
            close["context"] == "main"
                && close["turn_id"] == main_turn_id
                && close["path"] == "/v1/turns/cancel"
                && close.get("delegated").is_none()
        }));
    }
    side.finish().await;
    {
        let closes = server.state.closes.lock().unwrap();
        assert_eq!(closes.len(), 2);
        assert!(closes.iter().any(|close| {
            close["context"] == "side_chat"
                && close["turn_id"] == side_turn_id
                && close["path"] == "/v1/turns/finish"
                && close.get("delegated").is_none()
        }));
    }
    service.shutdown().await;
    let current = service.projection_now();
    assert!(
        service
            .begin_turn(HubReviewContext::Main, CancellationToken::new())
            .is_err()
    );
    let direct = service
        .set_route_mode(
            HubReviewContext::Main,
            HubRouteMode::Direct,
            current.settings_revision,
            current.connection_generation,
        )
        .await
        .unwrap();
    assert_eq!(
        direct
            .main_review
            .as_ref()
            .unwrap()
            .selection
            .preferred_model_id,
        "deep"
    );
    assert!(
        service
            .begin_turn(HubReviewContext::Main, CancellationToken::new())
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn request_cancellation_does_not_replace_the_admitted_turn_control() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let route = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    let admitted_cancel = CancellationToken::new();
    route.bind_run_control(admitted_cancel.clone());
    let turn_id = service.projection_now().active_main.unwrap().turn_id;
    let request_cancel = CancellationToken::new();
    let client = route.client();
    let mut output = Output::default();
    let request = client.stream_chat(route_request(), request_cancel.clone(), &mut output);
    let cancel_request = async {
        until(|| !server.state.prepares.lock().unwrap().is_empty()).await;
        request_cancel.cancel();
    };
    let (result, _) = tokio::join!(request, cancel_request);
    assert!(result.is_err());
    assert!(!admitted_cancel.is_cancelled());
    assert_eq!(
        service.projection_now().active_main.unwrap().turn_id,
        turn_id
    );
    assert!(server.state.gateway_requests.lock().unwrap().is_empty());
    assert!(server.state.closes.lock().unwrap().is_empty());

    // Closing immediately keeps the cancelled request as the most recent request.
    // It must not turn a live admitted owner into a cancelled scope.
    route.finish().await;
    assert!(service.projection_now().active_main.is_none());
    {
        let closes = server.state.closes.lock().unwrap();
        assert_eq!(closes.len(), 1);
        assert!(closes.iter().any(|close| {
            close["context"] == "main"
                && close["turn_id"] == turn_id
                && close["path"] == "/v1/turns/finish"
        }));
    }
    service.shutdown().await;
}

#[tokio::test]
async fn gateway_failures_and_invalid_grants_do_not_expose_a_transient_target() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let unavailable = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unavailable_endpoint =
        format!("http://{}/r/permit-1/v1", unavailable.local_addr().unwrap());
    drop(unavailable);
    let mut response = grant(&server, "deep");
    response["gateway_base_url"] = json!(unavailable_endpoint);
    *server.state.prepare_response.lock().unwrap() = response;
    let cancel = CancellationToken::new();
    let route = service
        .begin_turn(HubReviewContext::Main, cancel.clone())
        .unwrap()
        .unwrap();
    let mut output = Output::default();
    let error = route
        .client()
        .stream_chat(route_request(), cancel.clone(), &mut output)
        .await
        .unwrap_err();
    let evidence = format!(
        "{error:?}\n{error}\n{:?}\n{}",
        output.phases,
        serde_json::to_string(&service.projection_now()).unwrap()
    );
    for secret in [
        unavailable_endpoint.as_str(),
        "/r/permit-1",
        "request-token",
        "direct-private",
    ] {
        assert!(
            !evidence.contains(secret),
            "transient target escaped diagnostics"
        );
    }
    route.finish().await;
    for (field, bad) in [
        ("gateway_base_url", "http://192.0.2.1/r/permit-1/v1"),
        ("logical_model_id", "unreviewed"),
        ("provider_api_mode", "responses"),
        ("provider_profile", "openai_compatible_responses"),
        ("provider_profile", "lmstudio_responses"),
    ] {
        let mut response = grant(&server, "deep");
        response[field] = json!(bad);
        *server.state.prepare_response.lock().unwrap() = response;
        let route = service
            .begin_turn(HubReviewContext::Main, cancel.clone())
            .unwrap()
            .unwrap();
        assert!(
            route
                .client()
                .stream_chat(route_request(), cancel.clone(), &mut Output::default())
                .await
                .is_err()
        );
        route.finish().await;
    }
    assert!(server.state.gateway_requests.lock().unwrap().is_empty());
    service.shutdown().await;
}

#[tokio::test]
async fn hub_responses_uses_the_captured_adapter_and_never_replays_terminal_failures() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let mut ready = grant(&server, "deep");
    ready["provider_profile"] = json!("openai_compatible_responses");
    ready["provider_api_mode"] = json!("responses");
    *server.state.prepare_response.lock().unwrap() = ready;
    for (index, status) in ["completed", "failed", "incomplete", "truncated"]
        .into_iter()
        .enumerate()
    {
        let terminal = json!({"type":format!("response.{status}"),"response":{
            "id":"response-hub", "status":status,
            "output":[{"id":"message-hub","type":"message","role":"assistant","status":"completed",
                "content":[{"type":"output_text","text":"Hub Responses result","annotations":[]}]}],
            "error":{"code":"server_error","message":"fixture failure"},
            "incomplete_details":{"reason":"max_output_tokens"}
        }});
        *server.state.responses_stream.lock().unwrap() = if status == "truncated" {
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"response-hub\",\"status\":\"in_progress\"}}\n\n".into()
        } else {
            format!("data: {terminal}\n\n")
        };
        let cancel = CancellationToken::new();
        let route = service
            .begin_turn(HubReviewContext::Main, cancel.clone())
            .unwrap()
            .unwrap();
        let mut output = Output::default();
        let result = route
            .client()
            .stream_chat(route_request(), cancel, &mut output)
            .await;
        assert_eq!(
            result.is_ok(),
            status == "completed",
            "{status}: {result:?}"
        );
        if status == "completed" {
            assert_eq!(output.text, "Hub Responses result");
        }
        route.finish().await;
        let records = server.state.gateway_requests.lock().unwrap();
        assert_eq!(records.len(), index + 1, "no automatic retry on {status}");
        let (body, bearer, direct_header) = records.last().unwrap();
        assert_eq!(body["model"], "deep");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert!(body["input"].is_array());
        assert!(
            body["instructions"]
                .as_str()
                .unwrap()
                .contains("Keep the user's system instruction")
        );
        assert!(body.get("messages").is_none());
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(bearer, "Bearer request-token-01234567890123456789");
        assert!(!direct_header);
    }
    assert_eq!(server.state.prepares.lock().unwrap().len(), 4);
    service.shutdown().await;
}

#[tokio::test]
async fn runtime_policy_preserves_local_settings_and_refuses_catalog_drift_before_request() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let cancel = CancellationToken::new();
    let route = service
        .begin_turn(HubReviewContext::Main, cancel.clone())
        .unwrap()
        .unwrap();
    let mut direct = crate::config::ResolvedConfig::default();
    direct.model.model = "direct-preserved".into();
    direct.model.api_key_env = Some("DIRECT_SECRET_ENV".into());
    direct
        .model
        .extra_headers
        .insert("x-private".into(), "secret".into());
    direct.model.system_prompt = "user's instruction".into();
    direct.model.context_window = 12345;
    direct.model.window_source = crate::config::ContextWindowSource::Configured;
    direct.multi_agent.enabled = true;
    let runtime = route.runtime_config(&direct);
    assert_eq!(runtime.model.model, "deep");
    assert_eq!(runtime.model.system_prompt, direct.model.system_prompt);
    assert_eq!(runtime.model.context_window, direct.model.context_window);
    assert_eq!(
        runtime.permissions.access_mode,
        direct.permissions.access_mode
    );
    assert!(runtime.multi_agent.enabled);
    assert!(!runtime.model.supports_tools);
    assert!(runtime.model.api_key_env.is_none());
    assert!(runtime.model.extra_headers.is_empty());
    assert_eq!(direct.model.model, "direct-preserved");
    server.state.revision.store(2, Ordering::SeqCst);
    service
        .refresh(service.projection_now().connection_generation)
        .await
        .unwrap();
    let error = route
        .client()
        .stream_chat(route_request(), cancel, &mut Output::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains(HubError::ReviewRequired.code()));
    assert!(server.state.prepares.lock().unwrap().is_empty());
    route.finish().await;
    service.shutdown().await;
}

#[tokio::test]
async fn delayed_old_main_prepare_rejection_preserves_new_side_confirmation() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let both = save(&service, &main, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    enable(&service, both, HubReviewContext::Main).await;
    let cancel = CancellationToken::new();
    let route = service
        .begin_turn(HubReviewContext::Main, cancel.clone())
        .unwrap()
        .unwrap();
    server.state.block_prepare.store(true, Ordering::SeqCst);
    let client = route.client();
    let mut output = Output::default();
    let request = client.stream_chat(route_request(), cancel, &mut output);
    let review_newer = async {
        server.state.prepare_started.notified().await;
        server.state.revision.store(2, Ordering::SeqCst);
        let refreshed = service
            .refresh(service.projection_now().connection_generation)
            .await
            .unwrap();
        save(&service, &refreshed, HubReviewContext::SideChat, "fast")
            .await
            .unwrap();
        server.state.prepare_gate.add_permits(1);
    };
    let (result, _) = tokio::join!(request, review_newer);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains(HubError::ReviewRequired.code())
    );
    let projection = service.projection_now();
    assert_eq!(
        projection.main_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert_eq!(
        projection.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert!(projection.error.is_none());
    route.finish().await;
    service.shutdown().await;
}

#[tokio::test]
async fn gateway_claim_revision_rejection_invalidates_confirmation_without_direct_fallback() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    server
        .state
        .reject_gateway_review
        .store(true, Ordering::SeqCst);
    let cancel = CancellationToken::new();
    let route = service
        .begin_turn(HubReviewContext::Main, cancel.clone())
        .unwrap()
        .unwrap();
    let error = route
        .client()
        .stream_chat(route_request(), cancel, &mut Output::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains(HubError::ReviewRequired.code()));
    assert_eq!(
        service.projection_now().main_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert_eq!(server.state.gateway_requests.lock().unwrap().len(), 1);
    route.finish().await;
    service.shutdown().await;
}

#[test]
fn simultaneous_store_writers_never_overwrite_a_newer_revision() {
    let temp = tempfile::tempdir().unwrap();
    let store = store(&temp);
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let store = store.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                store.save(&HubSettings::default())
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(
        results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .all(|error| matches!(error, HubError::SettingsBusy | HubError::SettingsChanged))
    );
    assert_eq!(store.load().unwrap().revision, "1");
}

#[tokio::test]
async fn catalog_review_baselines_follow_independent_durable_reviews_across_refresh_and_restart() {
    use crate::hub::HubCatalogComparisonStatus;
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let persisted = store(&temp);
    let service = HubConnection::new(persisted.clone());
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    assert_eq!(
        main.main_catalog_comparison.status,
        HubCatalogComparisonStatus::Compared
    );
    let first = persisted.load().unwrap();
    let main_baseline = first.main_catalog_baseline.clone();
    assert_eq!(
        main_baseline.as_ref().unwrap().revision,
        CatalogRevision::new(1).unwrap()
    );
    assert!(first.side_chat_catalog_baseline.is_none());

    server.state.revision.store(2, Ordering::SeqCst);
    let refreshed = service
        .refresh(main.connection_generation.clone())
        .await
        .unwrap();
    assert_eq!(
        refreshed.main_catalog_comparison.reviewed_revision,
        Some(CatalogRevision::new(1).unwrap())
    );
    assert_eq!(
        refreshed.main_catalog_comparison.current_revision,
        Some(CatalogRevision::new(2).unwrap())
    );
    assert_eq!(
        persisted.load().unwrap().main_catalog_baseline,
        main_baseline
    );
    let side = save(&service, &refreshed, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    let both = persisted.load().unwrap();
    assert_eq!(both.main_catalog_baseline, main_baseline);
    assert_eq!(
        both.side_chat_catalog_baseline.as_ref().unwrap().revision,
        CatalogRevision::new(2).unwrap()
    );
    assert_eq!(
        save(&service, &refreshed, HubReviewContext::Main, "fast")
            .await
            .unwrap_err(),
        HubError::SettingsChanged
    );
    assert_eq!(persisted.load().unwrap(), both);

    service.shutdown().await;
    let restarted = HubConnection::new(persisted.clone());
    assert_eq!(
        restarted.projection_now().main_catalog_comparison.status,
        HubCatalogComparisonStatus::CurrentUnavailable
    );
    let reconnected = connect_service(&restarted, &server).await;
    assert_eq!(
        reconnected.main_catalog_comparison.reviewed_revision,
        main.main_catalog_comparison.reviewed_revision
    );
    assert_eq!(
        reconnected.side_chat_catalog_comparison.reviewed_revision,
        side.side_chat_catalog_comparison.reviewed_revision
    );
    assert_eq!(persisted.load().unwrap(), both);
    let reviewed = save(&restarted, &reconnected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    assert_eq!(
        reviewed.main_catalog_comparison.reviewed_revision,
        Some(CatalogRevision::new(2).unwrap())
    );
    assert_eq!(
        persisted.load().unwrap().side_chat_catalog_baseline,
        both.side_chat_catalog_baseline
    );
    restarted.shutdown().await;
}

#[tokio::test]
async fn main_and_side_are_independent_and_restart_is_disconnected_without_secrets() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let store = store(&temp);
    let service = HubConnection::new(store.clone());
    assert_eq!(
        service.projection().await.status,
        HubConnectionStatus::Disconnected
    );
    assert_eq!(server.state.registrations.load(Ordering::SeqCst), 0);
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let both = save(&service, &main, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    assert_eq!(both.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        both.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(
        both.main_review
            .as_ref()
            .unwrap()
            .selection
            .preferred_model_id,
        "deep"
    );
    assert_eq!(server.state.reviews.lock().unwrap().len(), 2);
    let serialized = serde_json::to_string(&both).unwrap();
    let durable = std::fs::read_to_string(temp.path().join("hub-settings.json")).unwrap();
    for text in [serialized, durable, format!("{both:?}")] {
        for secret in [
            BOOTSTRAP,
            "client-token",
            "desktop-0",
            "client_token",
            "authorization",
        ] {
            assert!(!text.contains(secret), "secret leaked");
        }
    }
    service.shutdown().await;
    assert!(server.state.sessions.lock().unwrap().is_empty());
    let restarted = HubConnection::new(store);
    let restart = restarted.projection().await;
    assert_eq!(restart.status, HubConnectionStatus::Disconnected);
    assert_eq!(
        restart.main_confirmation,
        HubReviewConfirmation::Unconfirmed
    );
    assert_eq!(restart.main_review, both.main_review);
    assert_eq!(restart.side_chat_review, both.side_chat_review);
    assert!(restart.catalog.is_none());
    assert_eq!(server.state.registrations.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn remote_review_failure_keeps_local_selection_unconfirmed_and_allows_explicit_retry() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    server.state.reject_review.store(true, Ordering::SeqCst);
    assert_eq!(
        save(&service, &connected, HubReviewContext::Main, "deep")
            .await
            .unwrap_err(),
        HubError::ReviewRequired
    );
    let failed = service.projection().await;
    assert_eq!(
        failed.main_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert!(failed.main_review.is_some());
    assert_ne!(failed.settings_revision, connected.settings_revision);
    assert_eq!(
        save(&service, &connected, HubReviewContext::Main, "fast")
            .await
            .unwrap_err(),
        HubError::SettingsChanged
    );
    server.state.reject_review.store(false, Ordering::SeqCst);
    assert_eq!(
        save(&service, &failed, HubReviewContext::Main, "deep")
            .await
            .unwrap()
            .main_confirmation,
        HubReviewConfirmation::Confirmed
    );
    service.shutdown().await;
}

#[tokio::test]
async fn abandoned_connect_is_revoked_and_cannot_resurrect_after_disconnect() {
    let server = Server::start(60_000).await;
    server
        .state
        .block_registration
        .store(true, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let worker = service.clone();
    let endpoint = server.endpoint.clone();
    let task = tokio::spawn(async move {
        worker
            .connect(
                endpoint,
                BOOTSTRAP.into(),
                "Desktop".into(),
                "0".into(),
                "0".into(),
            )
            .await
    });
    server.state.registration_started.notified().await;
    let connecting = service.projection().await;
    assert_eq!(connecting.status, HubConnectionStatus::Connecting);
    let disconnected = service
        .disconnect(connecting.connection_generation)
        .await
        .unwrap();
    server.state.registration_gate.add_permits(1);
    assert_eq!(
        task.await.unwrap().unwrap_err(),
        HubError::ConnectionChanged
    );
    until(|| server.state.sessions.lock().unwrap().is_empty()).await;
    let final_state = service.projection().await;
    assert_eq!(final_state.status, HubConnectionStatus::Disconnected);
    assert_eq!(
        final_state.connection_generation,
        disconnected.connection_generation
    );
    assert_eq!(final_state.settings_revision, "0");
    assert_eq!(server.state.catalogs.load(Ordering::SeqCst), 0);
    assert!(!temp.path().join("hub-settings.json").exists());
}

#[tokio::test]
async fn side_save_during_main_acknowledgement_preserves_both_independent_confirmations() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    server.state.block_main_review.store(true, Ordering::SeqCst);
    let worker = service.clone();
    let task =
        tokio::spawn(
            async move { save(&worker, &connected, HubReviewContext::Main, "deep").await },
        );
    server.state.review_started.notified().await;
    let pending_main = service.projection().await;
    assert_eq!(
        pending_main.main_confirmation,
        HubReviewConfirmation::Unconfirmed
    );
    let side = save(&service, &pending_main, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    assert_eq!(
        side.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    server.state.review_gate.add_permits(1);
    let completed = task.await.unwrap().unwrap();
    assert_eq!(completed.settings_revision, side.settings_revision);
    assert_eq!(
        completed.main_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(
        completed.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(server.state.reviews.lock().unwrap().len(), 2);
    service.shutdown().await;
}

#[tokio::test]
async fn stale_review_targets_never_persist_or_reach_the_remote_review_api() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    for (hub_id, revision, generation, expected) in [
        (
            "wrong-hub",
            "1",
            connected.connection_generation.as_str(),
            HubError::DifferentHub,
        ),
        (
            "hub-test",
            "2",
            connected.connection_generation.as_str(),
            HubError::ReviewRequired,
        ),
        ("hub-test", "1", "0", HubError::ConnectionChanged),
    ] {
        let revision = serde_json::from_value(json!(revision)).unwrap();
        assert_eq!(
            service
                .save_review(
                    HubReviewContext::Main,
                    selection("deep"),
                    hub_id.into(),
                    revision,
                    connected.settings_revision.clone(),
                    generation.into()
                )
                .await
                .unwrap_err(),
            expected
        );
        assert_eq!(
            service.projection().await.settings_revision,
            connected.settings_revision
        );
        assert!(store(&temp).load().unwrap().main_review.is_none());
    }
    assert!(server.state.reviews.lock().unwrap().is_empty());
    service.shutdown().await;
}

#[tokio::test]
async fn heartbeat_requires_review_while_the_new_catalog_response_is_pending() {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    assert_eq!(main.main_confirmation, HubReviewConfirmation::Confirmed);

    server.state.block_catalog.store(true, Ordering::SeqCst);
    server.state.revision.store(2, Ordering::SeqCst);
    tokio::time::timeout(
        Duration::from_secs(2),
        server.state.catalog_started.notified(),
    )
    .await
    .unwrap();

    // The old catalog and local CAS remain unchanged while HTTP is pending. The
    // projection must still distinguish this invalidation from a local save's pre-ack poll.
    let pending = service.projection().await;
    assert_eq!(pending.status, HubConnectionStatus::Connected);
    assert_eq!(pending.settings_revision, main.settings_revision);
    assert_eq!(pending.connection_generation, main.connection_generation);
    assert_eq!(
        pending.catalog.as_ref().unwrap().revision,
        CatalogRevision::new(1).unwrap()
    );
    assert_eq!(pending.error, Some("catalog_changed"));
    assert_eq!(
        pending.main_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert_eq!(
        pending.side_chat_confirmation,
        HubReviewConfirmation::Unconfirmed
    );
    assert!(!pending.can_enable_main_hub);
    assert!(!pending.can_enable_side_chat_hub);

    server.state.block_catalog.store(false, Ordering::SeqCst);
    server.state.catalog_gate.add_permits(1);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if service
                .projection()
                .await
                .catalog
                .as_ref()
                .unwrap()
                .revision
                == CatalogRevision::new(2).unwrap()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let refreshed = service.projection().await;
    assert_eq!(refreshed.error, None);
    assert_eq!(refreshed.settings_revision, main.settings_revision);
    assert_eq!(
        refreshed.main_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert!(!refreshed.can_enable_main_hub);
    let reviewed = save(&service, &refreshed, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    assert_eq!(reviewed.main_confirmation, HubReviewConfirmation::Confirmed);
    assert!(reviewed.can_enable_main_hub);
    service.shutdown().await;
}

#[tokio::test]
async fn delayed_heartbeat_does_not_erase_newer_explicit_review_acknowledgements() {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    server.state.block_heartbeat.store(true, Ordering::SeqCst);
    server.state.revision.store(2, Ordering::SeqCst);
    server.state.heartbeat_started.notified().await;
    let refreshed = service
        .refresh(connected.connection_generation)
        .await
        .unwrap();
    let main = save(&service, &refreshed, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let both = save(&service, &main, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    assert_eq!(both.main_confirmation, HubReviewConfirmation::Confirmed);
    server.state.block_heartbeat.store(false, Ordering::SeqCst);
    server.state.heartbeat_gate.add_permits(1);
    until(|| server.state.heartbeats.load(Ordering::SeqCst) >= 2).await;
    let current = service.projection().await;
    assert_eq!(current.main_confirmation, HubReviewConfirmation::Confirmed);
    assert_eq!(
        current.side_chat_confirmation,
        HubReviewConfirmation::Confirmed
    );
    assert_eq!(server.state.catalogs.load(Ordering::SeqCst), 2);
    service.shutdown().await;
}

#[tokio::test]
async fn remote_revision_rejection_immediately_invalidates_both_old_confirmations() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let both = save(&service, &main, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    server.state.revision.store(2, Ordering::SeqCst);
    server.state.reject_review.store(true, Ordering::SeqCst);
    assert_eq!(
        save(&service, &both, HubReviewContext::Main, "deep")
            .await
            .unwrap_err(),
        HubError::ReviewRequired
    );
    let current = service.projection().await;
    assert_eq!(
        current.main_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert_eq!(
        current.side_chat_confirmation,
        HubReviewConfirmation::ReviewRequired
    );
    assert_eq!(current.error, Some("catalog_changed"));
    service.shutdown().await;
}

#[tokio::test]
async fn heartbeat_detects_revision_changes_and_auth_loss_without_reconnect() {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    server.state.revision.store(2, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let current = service.projection().await;
            if current.main_confirmation == HubReviewConfirmation::ReviewRequired {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    server.state.reject_heartbeat.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let current = service.projection().await;
            if current.status == HubConnectionStatus::Stale {
                assert_eq!(current.error, Some("unauthorized"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let count = server.state.heartbeats.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(server.state.heartbeats.load(Ordering::SeqCst), count);
    assert_eq!(server.state.registrations.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn auth_failure_refusal_and_corrupt_startup_are_safe_and_do_not_overwrite_settings() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    assert_eq!(
        service
            .connect(
                server.endpoint.clone(),
                "wrong-token-012345678901234567890".into(),
                "Desktop".into(),
                "0".into(),
                "0".into()
            )
            .await
            .unwrap_err(),
        HubError::Unauthorized
    );
    let current = service.projection().await;
    assert_eq!(current.error, Some("unauthorized"));
    assert!(!temp.path().join("hub-settings.json").exists());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    assert_eq!(
        service
            .connect(
                endpoint,
                BOOTSTRAP.into(),
                "Desktop".into(),
                "0".into(),
                current.connection_generation
            )
            .await
            .unwrap_err(),
        HubError::Unavailable
    );
    std::fs::write(temp.path().join("hub-settings.json"), "broken").unwrap();
    let corrupt = HubConnection::new(store(&temp));
    assert_eq!(corrupt.projection().await.error, Some("settings_invalid"));
    assert_eq!(
        corrupt
            .connect(
                server.endpoint.clone(),
                BOOTSTRAP.into(),
                "Desktop".into(),
                "0".into(),
                "0".into()
            )
            .await
            .unwrap_err(),
        HubError::SettingsInvalid
    );
    assert_eq!(server.state.registrations.load(Ordering::SeqCst), 0);
    assert_eq!(
        std::fs::read_to_string(temp.path().join("hub-settings.json")).unwrap(),
        "broken"
    );
}

#[tokio::test]
async fn endpoint_switch_clears_both_reviews_and_same_endpoint_replacement_is_rejected() {
    let server = Server::start(60_000).await;
    let other = Server::start(60_000).await;
    *other.state.hub_id.lock().unwrap() = "hub-other".into();
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let main = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    let both = save(&service, &main, HubReviewContext::SideChat, "fast")
        .await
        .unwrap();
    *server.state.hub_id.lock().unwrap() = "replacement-hub".into();
    assert_eq!(
        service
            .connect(
                server.endpoint.clone(),
                BOOTSTRAP.into(),
                "Desktop".into(),
                both.settings_revision,
                both.connection_generation
            )
            .await
            .unwrap_err(),
        HubError::DifferentHub
    );
    assert!(service.projection().await.main_review.is_some());
    let switched = connect_service(&service, &other).await;
    assert_eq!(switched.hub_id.as_deref(), Some("hub-other"));
    assert!(switched.main_review.is_none());
    assert!(switched.side_chat_review.is_none());
    assert_eq!(
        switched.main_confirmation,
        HubReviewConfirmation::Unconfirmed
    );
    service.shutdown().await;
}

#[test]
fn delegated_ids_keep_increasing_when_the_clock_moves_back() {
    let issued = ulid::Ulid::from_parts(1_800_000_000_000, 7);
    // The PC clock moved back by an hour: a fresh ID would sort before the last one,
    // and the Hub would reject it once the last one is behind its retired boundary.
    let behind = ulid::Ulid::from_parts(1_800_000_000_000 - 3_600_000, 99);
    let next = next_increasing_ulid(Some(issued), behind);
    assert!(next > issued);
    assert_eq!(next.timestamp_ms(), issued.timestamp_ms());
    let same_time = ulid::Ulid::from_parts(1_800_000_000_000, 7);
    assert!(next_increasing_ulid(Some(issued), same_time) > issued);
    // A normal clock keeps using the fresh time-ordered ID.
    let ahead = ulid::Ulid::from_parts(1_800_000_000_001, 0);
    assert_eq!(next_increasing_ulid(Some(issued), ahead), ahead);
    assert_eq!(next_increasing_ulid(None, behind), behind);
}

#[tokio::test]
async fn a_single_failed_heartbeat_preserves_the_active_stream_and_next_request() {
    let server = Server::start(100).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let route = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    let client = route.client();
    client
        .stream_chat(
            route_request(),
            CancellationToken::new(),
            &mut Output::default(),
        )
        .await
        .unwrap();
    server
        .state
        .fail_one_heartbeat
        .store(true, Ordering::SeqCst);
    until(|| !server.state.fail_one_heartbeat.load(Ordering::SeqCst)).await;
    let beats = server.state.activities.lock().unwrap().len();
    until(|| {
        server.state.activities.lock().unwrap().len() > beats
            || service.projection_now().status == HubConnectionStatus::Stale
    })
    .await;
    assert_eq!(
        service.projection_now().status,
        HubConnectionStatus::Connected
    );
    client
        .stream_chat(
            route_request(),
            CancellationToken::new(),
            &mut Output::default(),
        )
        .await
        .unwrap();
    assert_eq!(server.state.registrations.load(Ordering::SeqCst), 1);
    route.finish().await;
}
#[tokio::test]
async fn unchanged_model_survives_other_catalog_edits_during_turn() {
    let server = Server::start(60000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;
    let route = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    let client = route.client();
    client
        .stream_chat(
            route_request(),
            CancellationToken::new(),
            &mut Output::default(),
        )
        .await
        .unwrap();
    server.state.revision.store(2, Ordering::SeqCst);
    service
        .refresh(service.projection_now().connection_generation)
        .await
        .unwrap();
    client
        .stream_chat(
            route_request(),
            CancellationToken::new(),
            &mut Output::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        server.state.prepares.lock().unwrap().last().unwrap()["reviewed_revision"],
        "1"
    );
    route.finish().await;
}

#[tokio::test]
async fn review_catalog_edit_then_first_approval_or_child() {
    for used_before in [false, true] {
        let server = Server::start(60000).await;
        let temp = tempfile::tempdir().unwrap();
        let service = HubConnection::new(store(&temp));
        let connected = connect_service(&service, &server).await;
        let main = save(&service, &connected, HubReviewContext::Main, "deep")
            .await
            .unwrap();
        let approved = save(&service, &main, HubReviewContext::Approve, "fast")
            .await
            .unwrap();
        let enabled = enable(&service, approved, HubReviewContext::Main).await;
        enable(&service, enabled, HubReviewContext::Approve).await;
        let route = service
            .begin_turn(HubReviewContext::Main, CancellationToken::new())
            .unwrap()
            .unwrap();
        *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
        route
            .client()
            .stream_chat(
                route_request(),
                CancellationToken::new(),
                &mut Output::default(),
            )
            .await
            .unwrap();
        if used_before {
            *server.state.prepare_response.lock().unwrap() = grant(&server, "fast");
            let r = route
                .begin_approve_review(CancellationToken::new())
                .unwrap()
                .unwrap();
            r.client()
                .stream_chat(
                    route_request(),
                    CancellationToken::new(),
                    &mut Output::default(),
                )
                .await
                .unwrap();
            r.finish().await;
            *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
        }
        server.state.revision.store(2, Ordering::SeqCst);
        service
            .refresh(service.projection_now().connection_generation)
            .await
            .unwrap();
        let next = route
            .client()
            .stream_chat(
                route_request(),
                CancellationToken::new(),
                &mut Output::default(),
            )
            .await;
        next.unwrap();
        let approval = route.begin_approve_review(CancellationToken::new());
        let child = route.fork_delegated(CancellationToken::new());
        assert!(
            approval.is_ok() && child.is_ok(),
            "approval: {:?}, child: {:?}",
            approval.as_ref().err(),
            child.as_ref().err()
        );
        let child = child.unwrap();
        child
            .client()
            .stream_chat(
                route_request(),
                CancellationToken::new(),
                &mut Output::default(),
            )
            .await
            .unwrap();
        child.finish().await;
        let approval = approval.unwrap().unwrap();
        *server.state.prepare_response.lock().unwrap() = grant(&server, "fast");
        approval
            .client()
            .stream_chat(
                route_request(),
                CancellationToken::new(),
                &mut Output::default(),
            )
            .await
            .unwrap();
        approval.finish().await;
        assert_eq!(
            server.state.prepares.lock().unwrap().last().unwrap()["reviewed_revision"],
            "1"
        );
        route.finish().await;
        assert!(matches!(
            service.begin_turn(HubReviewContext::Main, CancellationToken::new()),
            Err(HubError::ReviewRequired)
        ));
    }
}

#[tokio::test]
async fn an_optional_suggestion_neither_queues_nor_blocks_the_next_main_turn() {
    let server = Server::start(60_000).await;
    let temp = tempfile::tempdir().unwrap();
    let service = HubConnection::new(store(&temp));
    let connected = connect_service(&service, &server).await;
    let reviewed = save(&service, &connected, HubReviewContext::Main, "deep")
        .await
        .unwrap();
    enable(&service, reviewed, HubReviewContext::Main).await;

    // A busy Hub is for people who are waiting. The suggestion gives up at once.
    let route = service
        .begin_suggestion(CancellationToken::new())
        .unwrap()
        .unwrap();
    let error = route
        .client()
        .stream_chat(
            route_request(),
            CancellationToken::new(),
            &mut Output::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        crate::error::LlmError::Hub(HubError::RouteBusy)
    ));
    route.finish().await;
    let prepares = server.state.prepares.lock().unwrap().len();
    assert_eq!(prepares, 1);

    *server.state.prepare_response.lock().unwrap() = grant(&server, "deep");
    let cancel = CancellationToken::new();
    let suggestion = service.begin_suggestion(cancel.clone()).unwrap().unwrap();
    let main = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    assert!(cancel.is_cancelled());
    assert!(matches!(
        service.begin_suggestion(CancellationToken::new()),
        Err(HubError::RouteBusy)
    ));
    let client = main.client();
    let mut output = Output::default();
    let run = client.stream_chat(route_request(), CancellationToken::new(), &mut output);
    let close = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The Hub would reject this turn while it still holds the suggestion.
        assert_eq!(server.state.prepares.lock().unwrap().len(), prepares);
        suggestion.finish().await;
    };
    let (result, ()) = tokio::join!(run, close);
    result.unwrap();
    assert!(service.projection_now().active_main.is_some());
    main.finish().await;

    // An aborted worker must not leave the user's turn waiting.
    let suggestion = service
        .begin_suggestion(CancellationToken::new())
        .unwrap()
        .unwrap();
    let main = service
        .begin_turn(HubReviewContext::Main, CancellationToken::new())
        .unwrap()
        .unwrap();
    drop(suggestion);
    tokio::time::timeout(
        Duration::from_secs(5),
        main.client().stream_chat(
            route_request(),
            CancellationToken::new(),
            &mut Output::default(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    main.finish().await;
    service.shutdown().await;
}
