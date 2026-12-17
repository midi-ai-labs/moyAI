use super::*;
use serde_json::json;

impl Run {
    /// Same provider, credentials, concurrency gate, cancellation and accounting
    /// as a regular request. No tools or assistant history for intermediate JSON.
    pub(super) async fn extract(
        &self,
        agent: &AgentLoop,
        request: &AgentRunRequest,
        tally: &mut TurnTally,
        sink: &mut dyn RunEventSink,
    ) -> Result<Result<ledger::Plan, &'static str>, AgentError> {
        let input = self
            .sources
            .iter()
            .enumerate()
            .filter(|(_, s)| s.current)
            .map(|(id, s)| json!({"id":id,"name":s.name(),"text":s.text}))
            .collect::<Vec<_>>();
        let config = request.turn.resolved_config().runtime_config();
        let mut chat = ChatRequest::new(
            request.turn.provider_target().clone(),
            request.model_profile(),
            include_str!("../../../assets/prompts/fre-plan.md").to_owned(),
            vec![ModelMessage::User {
                content: json!({"sources":input}).to_string(),
            }],
            vec![],
            None,
            crate::config::ProviderReasoningCapability::Unsupported,
            config.model.extra_headers.clone(),
        );
        chat.pending_system_prompt_tokens = agent.llm.pending_system_prompt_tokens();
        chat.validate_provider_lifecycle()?;
        let margin = config.session.overflow_margin_tokens;
        let status = ContextWindowTokenStatus::for_request(&chat, margin);
        if status.token_limit_reached {
            return Ok(Err("抽出用の文脈の上限を超えました"));
        }
        if chat.pending_system_prompt_tokens.is_none() {
            sink.emit(RunEvent::ModelRequestPrepared {
                session_id: request.session.session.id,
                diagnostics: request_diagnostics(&chat, margin, Some(status)),
            })?;
        }
        renew_admission_lease(&agent.store, request).await?;
        tally.model_request_count += 1;
        let Some((response, collector)) = agent
            .execute_model_request(request, chat, ModelResponseId::new(), sink, true)
            .await?
        else {
            return Ok(Err("抽出を中断しました"));
        };
        ensure_admission_active(&agent.store, request).await?;
        match response {
            Ok(summary) => {
                tally
                    .cumulative_token_usage
                    .record_response(summary.usage.as_ref());
                if !matches!(summary.finish_reason, FinishReason::Stop)
                    || !collector.tool_calls.is_empty()
                {
                    return Ok(Err(
                        "抽出が完了しなかったか、許可していない操作が含まれます",
                    ));
                }
                Ok(ledger::parse(&collector.text))
            }
            Err(err) => {
                tally
                    .cumulative_token_usage
                    .record_response(err.token_usage());
                Ok(Err("モデルから抽出結果を取得できませんでした"))
            }
        }
    }
}
