//! An optional suggestion for the next request. It never delays the user's work:
//! failure means no suggestion, and new work cancels it before starting.
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::app::DesktopController;
use crate::app::App;
use crate::config::{ResolvedConfig, ResolvedTurnConfig};
use crate::hub::HubTurnRoute;
use crate::llm::{LlmClient, OpenAiCompatClient, resolve_api_key_from_env};
use crate::session::SessionId;
use crate::storage::StoreBundle;
use crate::tui::state::RunStatus;

/// The last few requests show both the goal and how the user usually writes.
const DIALOGUE_LINES: usize = 6;
/// A longer text would not be readable at a glance in the empty input box.
const MAX_CHARS: usize = 200;

impl DesktopController {
    pub(crate) fn start_next_prompt(
        &mut self,
        session_id: &str,
    ) -> Option<oneshot::Receiver<Option<String>>> {
        let session = self.state.app_state.current_session_id?;
        if session.to_string() != session_id
            || !self.state.view.next_prompt_enabled
            || self.state.view.hub_project_open
            || self.new_work_refusal().is_some()
            || self.state.app_state.run_status != RunStatus::Completed
            || self.state.app_state.prompt_review.is_some()
            || self.state.is_busy()
            || self.state.navigation_loading()
            || self.state.background_mutation_pending()
            || self.state.post_run_refresh_pending()
            || self.main_or_side_run_active()
        {
            return None;
        }
        let cancel = self.replace_next_prompt_token();
        let route = match &self.state.hub_connection {
            Some(hub) => hub.begin_suggestion(cancel.clone()).ok()?,
            None => None,
        };
        let App { store, .. } = &self.app;
        let store = store.clone();
        let mut config = self.state.provider_config.effective_config.clone();
        // A late suggestion is worthless, so do not keep retrying a failing host.
        config.model.max_retries = 0;
        let (sender, receiver) = oneshot::channel();
        self.track_background_worker(std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let text = runtime.block_on(async {
                let text = suggest(&store, session, &config, route.as_ref(), cancel.clone()).await;
                if let Some(route) = route {
                    route.finish().await;
                }
                text
            });
            let _ = sender.send(text.filter(|_| !cancel.is_cancelled()));
        }));
        Some(receiver)
    }
}

async fn suggest(
    store: &StoreBundle,
    session: SessionId,
    config: &ResolvedConfig,
    route: Option<&HubTurnRoute>,
    cancel: CancellationToken,
) -> Option<String> {
    let dialogue =
        crate::storage::project_memory::recent_dialogue(store, session, DIALOGUE_LINES).ok()?;
    if dialogue.is_empty() {
        return None;
    }
    let (turn, client): (_, std::sync::Arc<dyn LlmClient>) = match route {
        Some(route) => (
            ResolvedTurnConfig::from_effective(&route.runtime_config(config)).ok()?,
            route.client(),
        ),
        None => {
            let key = resolve_api_key_from_env(config.model.api_key_env.as_deref()).ok()?;
            (
                ResolvedTurnConfig::from_effective(config).ok()?,
                std::sync::Arc::new(OpenAiCompatClient::new(key)),
            )
        }
    };
    let input = input(&dialogue);
    let reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => return None,
        reply = crate::tui::prompt_enhance::complete_text(
            "next prompt",
            include_str!("../../assets/prompts/next-prompt.md"),
            &turn,
            client.as_ref(),
            &input,
            cancel.clone(),
        ) => reply.ok()?,
    };
    suggestion(&reply)
}

fn input(dialogue: &[(bool, String)]) -> String {
    let messages: Vec<_> = dialogue
        .iter()
        .map(|(user, text)| {
            serde_json::json!({"author": if *user { "user" } else { "assistant" }, "text": text})
        })
        .collect();
    serde_json::json!({ "conversation": messages }).to_string()
}

/// Accept one short line only. Anything else is a reply to the user, not a request by them.
fn suggestion(reply: &str) -> Option<String> {
    let mut text = reply.trim();
    for (open, close) in [('「', '」'), ('"', '"'), ('`', '`')] {
        if let Some(inner) = text
            .strip_prefix(open)
            .and_then(|rest| rest.strip_suffix(close))
            && !inner.contains([open, close])
        {
            text = inner.trim();
        }
    }
    (!text.is_empty()
        && !text.trim_end_matches('.').eq_ignore_ascii_case("none")
        && !text.contains(['\n', '\r'])
        && text.chars().count() <= MAX_CHARS)
        .then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::suggestion;

    #[test]
    fn only_one_short_request_is_suggested() {
        for (reply, expected) in [
            (
                "  その方針で実装してください。\n",
                Some("その方針で実装してください。"),
            ),
            ("「テストも実行して」", Some("テストも実行して")),
            ("「A」と「B」を比べて", Some("「A」と「B」を比べて")),
            ("NONE", None),
            ("None.", None),
            ("", None),
            ("候補です。\n1. テストする", None),
        ] {
            assert_eq!(suggestion(reply).as_deref(), expected, "{reply}");
        }
        assert_eq!(suggestion(&"あ".repeat(201)), None);
    }
}
