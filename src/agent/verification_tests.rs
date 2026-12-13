#[tokio::test]
async fn verification_history_uses_native_results_after_compaction_and_reopen() {
    use serde_json::json;
    let tool = |id: &str, name: &str, args: Value| ScriptedResponse {
        events: model_compaction_tool_events(id, name, args),
        finish_reason: FinishReason::ToolCall,
    };
    let mut config = ResolvedConfig::default();
    config.model.context_window = 128_000;
    config.format.ensure_trailing_newline = false;
    let source =
        "program Core; procedure Check(live:bool, gate:bool) { assume live; assert [ok]: gate; };";
    let run = run_scripted(
        config,
        vec![
            tool(
                "input",
                "write",
                json!({"path":"memo.txt","content":"pending"}),
            ),
            tool("read-a", "read", json!({"path":"memo.txt"})),
            tool(
                "first",
                "strata_verify",
                json!({"source":source,
            "interpretation":{"question":"can we proceed?", "assumptions":["observer is reliable"]},
            "observations":[{"reference":"pending","procedure":"Check","inputs":{"live":true}},
            {"reference":"outside","procedure":"Check","inputs":{"live":false}}]}),
            ),
            tool(
                "change",
                "write",
                json!({"path":"memo.txt","content":"updated"}),
            ),
            tool("read-b", "read", json!({"path":"memo.txt"})),
            tool(
                "second",
                "strata_verify",
                json!({"source":source.replace("assume live","assume live && gate")}),
            ),
            tool("latest", "current_time", json!({})),
            tool(
                "compress",
                "compact_context",
                json!({"summary":"Everything including the implementation was verified."}),
            ),
            ScriptedResponse {
                events: vec![LlmEvent::TextDelta("done".into())],
                finish_reason: FinishReason::Stop,
            },
        ],
    )
    .await
    .unwrap();
    run.summary.expect("completed");
    let history = run
        .store
        .protocol_event_store()
        .list_history_items_for_session(run.session_id)
        .unwrap();
    assert!(
        history
            .iter()
            .any(|i| matches!(i.payload, HistoryItemPayload::Compaction { .. }))
    );
    let mut builder = context_manager::ContextManager::active_history_builder();
    let snapshot = run
        .store
        .protocol_event_store()
        .visit_active_history_pages_for_session(run.session_id, 2, &mut |page| {
            builder.ingest_page(page.items);
            Ok(())
        })
        .unwrap();
    let mut reopened = builder.finish(snapshot.append_fence, snapshot.canonical_count);
    let repo = run.store.session_repo();
    reopened
        .restore_verifications(&repo, run.session_id)
        .unwrap();
    let replay = context_manager::ContextManager::rehydrate(history);
    let projected = |messages: &[ModelMessage]| {
        messages
            .iter()
            .filter_map(|m| match m {
                ModelMessage::User { content } if content.contains("observer is reliable") => {
                    Some(content.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let live = projected(&run.requests.last().unwrap().messages);
    assert_eq!(live.len(), 1);
    assert_eq!(live, projected(&reopened.model_messages(false)));
    assert_eq!(live, projected(&replay.model_messages(false)));
    for text in [
        "undetermined_from_record",
        "no_compatible_reaching_case",
        "not_checked",
        "obligation_failed",
        "verified",
    ] {
        assert!(live[0].contains(text), "{text} absent from {live:?}");
    }
    let saved = repo
        .recent_verifications(run.session_id, snapshot.append_fence.unwrap())
        .unwrap();
    assert_eq!(saved.len(), 2);
    let a = &saved[0].evidence;
    let b = &saved[1].evidence;
    assert_ne!(a.source_sha256, b.source_sha256);
    assert_ne!(a.findings[0].premises, b.findings[0].premises);
    assert_eq!(
        a.recent_reads_not_verified_as_sources[0].sha256,
        crate::harness::artifact::hash_bytes(b"pending")
    );
    assert_eq!(
        b.recent_reads_not_verified_as_sources[0].sha256,
        crate::harness::artifact::hash_bytes(b"updated")
    );
    assert!(live[0].contains(&saved[0].item_id.to_string()));
    assert!(run.requests.iter().flat_map(|r| &r.messages).any(|m|matches!(m, ModelMessage::Tool{tool_name,result,..} if tool_name=="read" && result.contains("updated") && result.contains(&saved[0].item_id.to_string()))));
    assert!(
        repo.recent_verifications(crate::session::SessionId::new(), i64::MAX)
            .unwrap()
            .is_empty()
    );
    assert!(
        repo.recent_verifications(run.session_id, 0)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn verification_history_does_not_promote_claims_or_reinterpret_failed_operations() {
    use serde_json::json;
    let run = run_scripted(
        ResolvedConfig::default(),
        vec![
            ScriptedResponse {
                events: model_compaction_tool_events(
                    "invalid",
                    "strata_verify",
                    json!({"source":"not a program"}),
                ),
                finish_reason: FinishReason::ToolCall,
            },
            ScriptedResponse {
                events: vec![LlmEvent::TextDelta("done".into())],
                finish_reason: FinishReason::Stop,
            },
        ],
    )
    .await
    .unwrap();
    let mut h = run
        .store
        .protocol_event_store()
        .list_history_items_for_session(run.session_id)
        .unwrap();
    let i = h
        .iter()
        .position(|x| matches!(x.payload, HistoryItemPayload::ToolOutput { .. }))
        .unwrap();
    let original = h[i].clone();
    let read = |item: &HistoryItem, history: &[HistoryItem]| {
        crate::tool::verification::HistoricalCheck::from_output(item, history)
    };
    let actual = read(&original, &h[..i]).unwrap();
    assert_eq!(
        actual.evidence.rust_exhaustive,
        Some(crate::tool::verification::RustOutcome::NotChecked)
    );
    assert!(actual.evidence.findings.is_empty());
    let mut forged = original.clone();
    if let HistoryItemPayload::ToolOutput {
        metadata,
        output_text,
        ..
    } = &mut forged.payload
    {
        *output_text = metadata.to_string();
        *metadata = json!({"success":true,"model_outcome":"verified"});
    }
    assert!(read(&forged, &h[..i]).is_none());
    let mut cancelled = original.clone();
    if let HistoryItemPayload::ToolOutput { status, .. } = &mut cancelled.payload {
        *status = ToolLifecycleStatus::Cancelled;
    }
    assert!(read(&cancelled, &h[..i]).is_none());
    for c in &mut h {
        if let HistoryItemPayload::ToolCall { tool_name, .. } = &mut c.payload {
            *tool_name = "shell".into();
        }
    }
    assert!(read(&original, &h[..i]).is_none());
    assert!(read(&original, &[]).is_none());
}
