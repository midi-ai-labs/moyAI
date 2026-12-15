//! Opt-in test transport for a single, tool-free review. Never persist a model session.
use super::*;
use crate::config::{ConfigLoader, ProviderReasoningCapability};
use crate::device_network::{DeviceClient, DeviceIdentityStore, DeviceSettingsStore, reset};
use crate::llm::{
    LlmEvent, ModelMessage, model_policy::ModelPolicy, validate_toolless_text_response,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::PathBuf, time::Instant};

const MODEL: &str = "Qwen4-35B-A3B-oQ6h-ngram-mtp";

// Use Desktop's catalog checks and review protocol with an isolated settings store.
async fn select_models(
    connection: &HubConnection,
    client: &DeviceClient,
    saved: &HubSettings,
) -> Result<(), HubError> {
    let mut state = connection
        .connect_device(&client.endpoint(), client.http(), false, None)
        .await?;
    let catalog = state.catalog.take().ok_or(HubError::Unavailable)?;
    HubConnection::check_saved_catalog(saved, &catalog)?;
    let mut matches = catalog.models.iter().filter(|m| m.label == MODEL);
    let model = matches.next().ok_or(HubError::ModelRemoved)?;
    if matches.next().is_some() || model.system_prompt.is_empty() {
        return Err(HubError::InvalidSelection);
    }
    for role in HubReviewContext::ALL {
        let selection = HubSelection {
            allowed_model_ids: [model.id.clone()].into(),
            preferred_model_id: model.id.clone(),
            required_capabilities: ["tools".to_string()].into(),
            wait_policy: crate::hub::HubWaitPolicy::WaitForPreferred,
            affinity_turns: 1,
        };
        state = connection
            .save_review(
                role,
                selection,
                catalog.hub_id.clone(),
                catalog.revision,
                state.settings_revision,
                state.connection_generation,
            )
            .await?;
        state = connection
            .set_route_mode(
                role,
                HubRouteMode::Hub,
                state.settings_revision,
                state.connection_generation,
            )
            .await?;
    }
    if [
        &state.main_review,
        &state.side_chat_review,
        &state.approve_review,
    ]
    .iter()
    .any(|r| {
        !r.as_ref().is_some_and(|s| {
            s.selection.preferred_model_id == model.id && s.reviewed_revision == catalog.revision
        })
    }) {
        return Err(HubError::ReviewRequired);
    }
    Ok(())
}

struct Capture<'a> {
    model: &'a crate::hub::HubModel,
    prepared: bool,
    text: String,
    tool_call: bool,
}

impl LlmEventSink for Capture<'_> {
    fn request_prepared(&mut self, request: &ChatRequest, _: &str) -> Result<(), LlmError> {
        let section =
            crate::system_prompt::hub_model_system_prompt_section(&self.model.system_prompt);
        if self.prepared
            || request.model.name != self.model.id
            || section.is_empty()
            || !request.system_prompt.ends_with(&section)
            || request.system_prompt.matches(&section).count() != 1
            || !request.tools.is_empty()
        {
            return Err(LlmError::Message(
                "Unexpected FRE evaluation request".into(),
            ));
        }
        self.prepared = true;
        Ok(())
    }

    fn push(&mut self, event: LlmEvent) -> Result<(), LlmError> {
        match event {
            LlmEvent::TextDelta(delta) => self.text.push_str(&delta),
            LlmEvent::ToolCallStart { .. } | LlmEvent::ToolCallArgsDelta { .. } => {
                self.tool_call = true
            }
            _ => {}
        }
        Ok(())
    }
}

async fn review(
    route: &HubTurnRoute,
    cfg: &ResolvedConfig,
    content: String,
    cancel: CancellationToken,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let model = route
        .inner
        .catalog
        .models
        .iter()
        .find(|m| m.id == route.logical_model() && m.label == MODEL)
        .ok_or("Main unavailable")?;
    let mut config = route.runtime_config(cfg);
    config.model.context_window = 49_152;
    let policy = ModelPolicy::from_config(&config);
    let mut sink = Capture {
        model,
        prepared: false,
        text: String::new(),
        tool_call: false,
    };
    let request = ChatRequest::new(
        ProviderTarget::from_resolved_config(&config)?,
        policy.transport_profile(config.model.provider_profile),
        format!(
            "{}\n\n{}",
            policy.base_instructions,
            include_str!("offline.md")
        ),
        vec![ModelMessage::User { content }],
        vec![],
        None,
        ProviderReasoningCapability::Unsupported,
        Default::default(),
    );
    let response = route
        .client()
        .stream_chat(request, cancel, &mut sink)
        .await?;
    let complete = sink.prepared
        && !sink.text.trim().is_empty()
        && validate_toolless_text_response("FRE", &response, sink.tool_call).is_ok();
    Ok(json!({
        "model":model.label, "revision":route.inner.catalog.revision,
        "selected":{"main":MODEL, "side":MODEL, "approve":MODEL},
        "hub_prompt_sha256":format!("{:x}", Sha256::digest(model.system_prompt.as_bytes())),
        "hub_prompt_chars":model.system_prompt.chars().count(), "prepared":sink.prepared,
        "window":policy.context_window, "effective_window":policy.effective_context_token_limit,
        "finish":response.finish_reason, "usage":response.usage, "complete":complete, "text":sink.text
    }))
}

async fn enrolled_connection(
    temp: &tempfile::TempDir,
) -> Result<(HubConnection, ResolvedConfig), Box<dyn std::error::Error>> {
    let path = crate::config::loader::global_config_path()?;
    let config = ConfigLoader::load(&path, None)?;
    let directory = path.with_file_name("device-network");
    let device = DeviceSettingsStore::new(directory.join("device.json")).load()?;
    let saved = HubSettingsStore::new(path.with_file_name("hub-settings.json")).load()?;
    let hub = device.hub_id.as_deref().ok_or("not enrolled")?;
    let id = device.device_id.ok_or("missing device")?;
    if saved.main_mode != HubRouteMode::Hub
        || saved.hub_id.as_deref() != Some(hub)
        || reset::execution_identity_reset(&directory, hub, &id)?
    {
        return Err("a current enrolled Main Hub connection is required".into());
    }
    let identity = DeviceIdentityStore::new(directory.join("identity.json"))
        .load()?
        .ok_or("no identity")?;
    let certificate = device.certificate_pem.as_deref().ok_or("no certificate")?;
    let client = DeviceClient::new(&config.device_network, Some((&identity, certificate)), id)?;
    let store = HubSettingsStore::new(
        camino::Utf8Path::from_path(temp.path())
            .ok_or("non-UTF8 path")?
            .join("hub-settings.json"),
    );
    let connection = HubConnection::new(store);
    if let Err(e) = select_models(&connection, &client, &saved).await {
        connection.shutdown().await;
        return Err(e.into());
    }
    Ok((connection, config))
}

#[tokio::test]
#[ignore = "prepares isolated Desktop selections from the live Hub, without a model request"]
async fn desktop_selections() -> Result<(), Box<dyn std::error::Error>> {
    let job = PathBuf::from(std::env::var("MOYAI_FRE_EVAL_JOB")?);
    let temp = tempfile::tempdir_in(&job)?;
    let (connection, _) = enrolled_connection(&temp).await?;
    connection.shutdown().await;
    let mut file = fs::File::create_new(job.join("desktop-selections.json"))?;
    file.write_all(&fs::read(temp.path().join("hub-settings.json"))?)?;
    Ok(())
}

#[tokio::test]
#[ignore = "uses the enrolled Desktop Main model and a live Hub permit"]
async fn hub_review() -> Result<(), Box<dyn std::error::Error>> {
    let job = PathBuf::from(std::env::var("MOYAI_FRE_EVAL_JOB")?);
    let content = fs::read_to_string(job.join("request.txt"))?;
    if content.is_empty() || content.len() > 128 * 1024 {
        return Err("bad input size".into());
    }
    let mut output = fs::File::create_new(job.join("response.json"))?;
    let started = Instant::now();
    let temp = tempfile::tempdir_in(&job)?;
    let (connection, config) = enrolled_connection(&temp).await?;
    let cancel = CancellationToken::new();
    let route = connection
        .begin_turn(HubReviewContext::Main, cancel.clone())?
        .ok_or("Hub only")?;
    let result = tokio::select! {
        result = review(&route, &config, content, cancel.clone()) => result,
        _ = tokio::time::sleep(Duration::from_secs(600)) => { cancel.cancel(); Err("deadline".into()) },
        _ = tokio::signal::ctrl_c() => { cancel.cancel(); Err("interrupted".into()) }
    };
    route.finish().await;
    connection.shutdown().await;
    let mut record = result?;
    record["elapsed_ms"] = json!(started.elapsed().as_millis());
    output.write_all(&serde_json::to_vec_pretty(&record)?)?;
    Ok(())
}
