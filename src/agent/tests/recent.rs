use super::*;
use crate::protocol::{CompactionLayout, CompactionMode};
use context_manager::ContextManager;

#[test]
fn declined_command_occupies_one_progress_line() {
    let root = camino::Utf8Path::new("workspace");
    let mut progress = work_progress::Progress::default();
    let call_id = ToolCallId::new();
    for item in [
        HistoryItemPayload::ToolCall {
            call_id,
            response_id: ModelResponseId::new(),
            model_call_id: "cmd".into(),
            tool_name: "shell".into(),
            arguments_json: serde_json::json!({"command":"echo example"}).to_string(),
        },
        HistoryItemPayload::ToolOutput {
            call_id,
            status: crate::protocol::ToolLifecycleStatus::Declined,
            title: "declined".into(),
            output_text: String::new(),
            metadata: serde_json::json!({}),
            success: Some(false),
        },
    ] {
        progress.observe(&item, root, root);
    }
    let summary = progress.render();
    assert_eq!(summary.matches("echo example").count(), 1);
    assert!(summary.contains("declined"));
}

#[tokio::test]
async fn project_memory_is_reference_only_and_absent_from_guardian() {
    let mut config = ResolvedConfig::default();
    config.permissions.access_mode = AccessMode::AutoReview;
    let prior = run_scripted(config.clone(), vec![finish("ready")])
        .await
        .unwrap();
    assert!(
        !prior.requests[0]
            .tools
            .iter()
            .any(|s| s.name == "read_memory")
    );
    let p = prior
        .store
        .session_repo()
        .get_session(prior.session_id)
        .await
        .unwrap()
        .project_id;
    let id = crate::storage::project_memory::tests::approved_text_fixture(
        &prior.store,
        p,
        prior.session_id,
    );
    let read = ScriptedResponse {
        events: vec![
            LlmEvent::ToolCallStart {
                call_id: "memory".into(),
                tool_name: "read_memory".into(),
            },
            LlmEvent::ToolCallArgsDelta {
                call_id: "memory".into(),
                delta: serde_json::json!({"id":id}).to_string(),
            },
        ],
        finish_reason: FinishReason::ToolCall,
    };
    let run = run_scripted_internal_with_prior_user_and_api_key_resolver(
        config,
        vec![
            read,
            scripted_reviewed_shell_call("guardian", "echo untrusted"),
            finish(r#"{"risk_level":"high","rationale":"uncertain effect"}"#),
            finish("done"),
        ]
        .into_iter()
        .map(ScriptedOutcome::Response)
        .collect(),
        None,
        vec![],
        crate::cli::ReviewDecision::Denied,
        RunControl::new(),
        None,
        false,
        None,
        None,
        None,
        true,
        None,
        None,
        Some(("check the work", false, &[], Some(&prior))),
    )
    .await
    .unwrap();
    assert!(run.summary.is_ok());
    assert!(
        run.requests[0]
            .tools
            .iter()
            .any(|s| s.name == "read_memory")
    );
    assert!(run.requests[0].messages.iter().any(|m|matches!(m,ModelMessage::Developer{content} if content.contains("historical approval")&&!content.contains("MEMORY_ONLY_APPROVED"))));
    assert!(
        serde_json::to_string(&run.requests[1].messages)
            .unwrap()
            .contains("MEMORY_ONLY_APPROVED")
    );
    let guardian = run
        .requests
        .iter()
        .find(|r| r.system_prompt.contains("independent permission guardian"))
        .unwrap();
    let input = serde_json::to_string(&guardian.messages).unwrap();
    assert!(!input.contains("MEMORY_ONLY_APPROVED") && !input.contains("historical approval"));
    assert!(guardian.tools.is_empty());
    assert!(
        run.events
            .iter()
            .any(|e| matches!(e, RunEvent::ToolCallDeclined { .. }))
    );
    let memory = crate::storage::project_memory::Memory::new(&run.store);
    memory
        .set_enabled(memory.generation().unwrap(), false)
        .unwrap();
}

fn finish(text: &str) -> ScriptedResponse {
    ScriptedResponse {
        events: vec![LlmEvent::TextDelta(text.into())],
        finish_reason: FinishReason::Stop,
    }
}

fn reopen(store: &StoreBundle, session: SessionId) -> ContextManager {
    let mut builder = ContextManager::active_history_builder();
    let snapshot = store
        .protocol_event_store()
        .visit_active_history_pages_for_session(session, 32, &mut |page| {
            builder.ingest_page(page.items);
            Ok(())
        })
        .unwrap();
    builder.finish(snapshot.append_fence, snapshot.canonical_count)
}

#[tokio::test]
async fn compaction_keeps_siblings_across_reopen_and_rejects_thin_summary() {
    let mut config = ResolvedConfig::default();
    config.model.context_window = 68_000;
    let mut siblings = scripted_read_call("left");
    siblings
        .events
        .extend(scripted_read_call_with_total("right", 65_000).events);
    let run = run_scripted_with_control_and_tool(
        config,
        vec![
            scripted_read_call("old"),
            siblings,
            finish("A single short response."),
            finish(VALID_COMPACTION_CHECKPOINT),
            finish("completed"),
        ],
        RunControl::new(),
        Arc::new(LargeReadOutputTool {
            output_chars: 40_000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(run.summary.unwrap().status(), SessionStatus::Completed);
    assert_eq!(
        run.compaction_diagnostics
            .iter()
            .map(|d| d.outcome)
            .collect::<Vec<_>>(),
        [
            CompactionDiagnosticOutcome::InvalidCheckpoint,
            CompactionDiagnosticOutcome::Committed
        ]
    );
    let resumed = reopen(&run.store, run.session_id).model_messages(false);
    let live = &run.requests.last().unwrap().messages;
    for messages in [live, &resumed] {
        let head = messages
            .iter()
            .position(context_manager::is_semantic_compaction_message)
            .unwrap();
        for name in ["left", "right"] {
            assert_eq!(messages[head+1..].iter().filter(|m|matches!(m, ModelMessage::Tool{call_id,result,..} if call_id==name && result.len()>=40_000)).count(),1);
        }
        assert!(
            !messages
                .iter()
                .any(|m| matches!(m,ModelMessage::Tool{call_id,..} if call_id=="old"))
        );
    }
    assert_eq!(
        run.events
            .iter()
            .filter(|e| matches!(e, RunEvent::ToolCallCompleted { .. }))
            .count(),
        3
    );
}

#[tokio::test]
async fn compaction_clips_only_projection_of_a_single_oversized_response() {
    let mut config = ResolvedConfig::default();
    config.model.context_window = 68_000;
    let run = run_scripted_with_control_and_tool(
        config,
        vec![scripted_read_call("one"), finish("done")],
        RunControl::new(),
        Arc::new(LargeReadOutputTool {
            output_chars: 320_000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(run.summary.unwrap().status(), SessionStatus::Completed);
    assert_eq!(run.requests.len(), 2);
    let persisted = run
        .store
        .protocol_event_store()
        .list_history_items_for_session(run.session_id)
        .unwrap();
    let id = history_tool_unit_ids(&persisted, "one")[1];
    let request = &run.requests[1];
    assert!(request_contains_model_call(request, "one"));
    assert!(request.messages.iter().any(|m|matches!(m,ModelMessage::Tool{call_id,result,..} if call_id=="one" && result.contains("completed")&&result.contains(&id.to_string())&&result.contains("omitted"))));
    assert!(!ContextWindowTokenStatus::for_request(request, 0).token_limit_reached);
    assert!(persisted.iter().any(|item|matches!(&item.payload,HistoryItemPayload::ToolOutput{output_text,..} if item.id==id&&output_text.len()>=320_000)));
    assert_eq!(
        run.events
            .iter()
            .filter(|e| matches!(e, RunEvent::ToolCallCompleted { .. }))
            .count(),
        1
    );
}

#[test]
fn compaction_thin_summary_boundary_counts_chars() {
    assert!(compaction::usable_summary("brief", 7_999));
    assert!(!compaction::usable_summary(&"字".repeat(199), 8_000));
    assert!(compaction::usable_summary(&"字".repeat(200), 8_000));
}

#[tokio::test]
async fn compaction_progress_distinguishes_failed_edit_and_sibling_paths() {
    let mut config = ResolvedConfig::default();
    config.model.context_window = 68_000;
    config.permissions.access_mode = AccessMode::FullAccess;
    let write = |id: &str, path: &str| ScriptedResponse {
        events: vec![
            LlmEvent::ToolCallStart {
                call_id: id.into(),
                tool_name: "write".into(),
            },
            LlmEvent::ToolCallArgsDelta {
                call_id: id.into(),
                delta: serde_json::json!({"path":path,"content":"draft"}).to_string(),
            },
        ],
        finish_reason: FinishReason::ToolCall,
    };
    let fail=ScriptedResponse{events:vec![
        LlmEvent::ToolCallStart{call_id:"revise".into(),tool_name:"apply_patch".into()},
        LlmEvent::ToolCallArgsDelta{call_id:"revise".into(),delta:serde_json::json!({"patch_text":"*** Begin Patch\n*** Update File: east/report.txt\n@@\n-missing\n+new\n*** End Patch"}).to_string()},
    ],finish_reason:FinishReason::ToolCall};
    let prior = run_scripted(config.clone(), vec![finish("ready")])
        .await
        .unwrap();
    for dir in ["east", "west"] {
        std::fs::create_dir(prior.root.join(dir)).unwrap();
    }
    let run = run_scripted_internal_with_prior_user_and_api_key_resolver(
        config,
        vec![
            write("east", "east/report.txt"),
            write("west", "west/report.txt"),
            fail,
            scripted_read_call("prior"),
            scripted_read_call_with_total("latest", 65_000),
            finish(""),
            finish(""),
            finish(""),
            finish(""),
            finish("completed"),
        ]
        .into_iter()
        .map(ScriptedOutcome::Response)
        .collect(),
        None,
        vec![],
        crate::cli::ReviewDecision::Approved,
        RunControl::new(),
        Some(Arc::new(LargeReadOutputTool {
            output_chars: 40_000,
        })),
        false,
        None,
        None,
        None,
        true,
        None,
        None,
        Some(("revise", false, &[], Some(&prior))),
    )
    .await
    .unwrap();
    assert_eq!(run.summary.unwrap().status(), SessionStatus::Completed);
    let messages = &run.requests.last().unwrap().messages;
    let note = messages
        .iter()
        .find_map(|m| match m {
            ModelMessage::User { content } if content.contains(compaction::WITHOUT_SUMMARY) => {
                Some(content)
            }
            _ => None,
        })
        .unwrap();
    assert!(
        note.contains("east/report.txt: created / then apply_patch failed"),
        "{note}"
    );
    assert!(note.contains("west/report.txt: created"));
    assert!(!note.contains("west/report.txt: created / then"));
    assert_eq!(
        std::fs::read_to_string(run.root.join("east/report.txt"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["draft"]
    );
}

// A saved-session replay is opt-in. It receives only exported HistoryItem
// arrays and creates all its own databases, never opening a user's profile.
#[test]
#[ignore = "requires MOYAI_TEST_HISTORY_DIR with JSON arrays of canonical history"]
fn compaction_replay_saved_boundaries() {
    let dir = std::env::var("MOYAI_TEST_HISTORY_DIR").unwrap();
    let mut files = std::fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect::<Vec<_>>();
    files.sort();
    let mut scenes = 0;
    for file in files {
        if file.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let records: Vec<HistoryItem> =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        for (i, old) in records.iter().enumerate() {
            let HistoryItemPayload::Compaction {
                summary: original, ..
            } = &old.payload
            else {
                continue;
            };
            let mut current = ContextManager::rehydrate(records[..i].to_vec());
            let units = current.automatic_compaction_units_excluding(&HashSet::new());
            let (n, last) = current.recent_boundary(&units, 65_536, false);
            let expected = current.model_messages_for_items(&units[last], false);
            let calls = expected
                .iter()
                .filter(|m| matches!(m, ModelMessage::Tool { .. }))
                .count();
            assert!(n > 0 && n <= last);
            let ids = flatten_compaction_unit_prefix(&units, n);
            let replaced =
                estimate_model_messages_tokens(&current.model_messages_for_items(&ids, false));
            let valid = compaction::usable_summary(
                original.split("\n\nHistorical evidence").next().unwrap(),
                replaced,
            );
            let mut progress = work_progress::Progress::default();
            let root = camino::Utf8Path::new(".");
            for row in &records[..i] {
                progress.observe(&row.payload, root, &root.join("workspace"));
            }
            let progress = progress.render();
            let size = estimate_text_tokens(&progress);
            if !valid
                || i == records
                    .iter()
                    .rposition(|x| matches!(x.payload, HistoryItemPayload::Compaction { .. }))
                    .unwrap()
            {
                println!(
                    "{} row={} {}",
                    file.file_name().unwrap().to_string_lossy(),
                    i + 1,
                    progress
                );
            }
            assert!(size <= work_progress::MAX_TOKENS);
            let mut note = current
                .checkpoint_with_source_records(
                    if valid {
                        VALID_COMPACTION_CHECKPOINT
                    } else {
                        compaction::WITHOUT_SUMMARY
                    },
                    &ids,
                )
                .unwrap();
            note.push_str(&progress);
            let mut event = old.clone();
            event.payload = HistoryItemPayload::Compaction {
                mode: CompactionMode::Automatic,
                layout: CompactionLayout::UserAnchoredCheckpoint,
                clm_checkpoint: None,
                preserved_user_messages: bounded_compaction_user_messages(
                    &current.compaction_user_messages_for_items(&ids),
                ),
                summary: note,
                replacement_item_ids: ids,
            };
            current.ingest_committed_delta(vec![event.clone()], None);
            let live = current.model_messages(false);
            let temp = tempfile::tempdir().unwrap();
            let root = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
            let paths = StoragePaths {
                data_dir: root.clone(),
                database_path: root.join("replay.sqlite3"),
                truncation_dir: root.join("truncation"),
            };
            {
                let sqlite = SqliteStore::open(&paths).unwrap();
                sqlite.migrate().unwrap();
                let store = sqlite.protocol_event_store();
                for row in records[..i].iter().chain([&event]) {
                    store.seed_history_item_for_test(row).unwrap();
                }
            }
            let store = StoreBundle::new(SqliteStore::open(&paths).unwrap());
            let restored = reopen(&store, old.session_id).model_messages(false);
            let expected = serde_json::to_value(&expected).unwrap();
            for messages in [&live, &restored] {
                let idx = messages
                    .iter()
                    .rposition(context_manager::is_semantic_compaction_message)
                    .unwrap();
                assert!(
                    messages[idx + 1..]
                        .windows(expected.as_array().unwrap().len())
                        .any(|w| serde_json::to_value(w).unwrap() == expected)
                );
            }
            assert_eq!(
                serde_json::to_value(live).unwrap(),
                serde_json::to_value(restored).unwrap()
            );
            scenes += 1;
            println!(
                "boundary {} row={} outputs={calls} replaced={replaced} usable={valid} progress={size} live=ok reopen=ok",
                scenes,
                i + 1
            );
        }
    }
    assert!(scenes > 0);
}

#[tokio::test]
async fn compaction_can_be_avoided_by_dropping_only_the_older_thoughts() {
    let mut config = ResolvedConfig::default();
    config.model.context_window = 68_000;
    let mut steps = vec![];
    for i in 0..4 {
        let response = if i == 3 {
            scripted_read_call_with_total("four", 65_000)
        } else {
            scripted_read_call(&format!("call-{i}"))
        };
        steps.push(ScriptedOutcome::WithContinuation(
            response,
            if i == 0 {
                "earlier thoughts ".repeat(4200)
            } else {
                format!("private-{i}")
            },
        ));
    }
    steps.push(ScriptedOutcome::Response(finish("completed")));
    let run = run_scripted_internal_with_pending_steers(
        config,
        steps,
        None,
        vec![],
        crate::cli::ReviewDecision::Approved,
        RunControl::new(),
        Some(Arc::new(LargeReadOutputTool { output_chars: 128 })),
        false,
    )
    .await
    .unwrap();
    assert_eq!(run.summary.unwrap().status(), SessionStatus::Completed);
    assert_eq!(run.requests.len(), 5);
    assert!(run.compaction_diagnostics.is_empty());
    let messages = &run.requests[4].messages;
    assert_eq!(
        messages
            .iter()
            .filter_map(|m| match m {
                ModelMessage::AssistantToolCalls {
                    continuation: Some(c),
                    ..
                } => Some(c.reasoning_content()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        ["private-1", "private-2", "private-3"]
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| matches!(m, ModelMessage::Tool { .. }))
            .count(),
        4
    );
}

#[tokio::test]
#[ignore = "requires an exported conversation containing a retired compaction call"]
async fn compaction_resume_retired_tool_history() {
    let json = std::fs::read(std::env::var("MOYAI_TEST_OLD_HISTORY").unwrap()).unwrap();
    let items: Vec<HistoryItem> = serde_json::from_slice(&json).unwrap();
    assert!(items.iter().any(|it|matches!(&it.payload,HistoryItemPayload::ToolCall{tool_name,..} if tool_name=="compact_context")));
    let before = run_scripted(ResolvedConfig::default(), vec![finish("begin")])
        .await
        .unwrap();
    for mut item in items {
        item.session_id = before.session_id;
        before
            .store
            .protocol_event_store()
            .seed_history_item_for_test(&item)
            .unwrap();
    }
    let run = run_scripted_internal_with_prior_user_and_api_key_resolver(
        ResolvedConfig::default(),
        vec![ScriptedOutcome::Response(finish("continued"))],
        None,
        vec![],
        crate::cli::ReviewDecision::Approved,
        RunControl::new(),
        None,
        false,
        None,
        None,
        None,
        true,
        None,
        None,
        Some(("continue", false, &[], Some(&before))),
    )
    .await
    .unwrap();
    assert_eq!(run.summary.unwrap().status(), SessionStatus::Completed);
    assert_eq!(run.requests.len(), 1);
    assert!(
        run.requests[0]
            .messages
            .iter()
            .any(context_manager::is_semantic_compaction_message)
    );
    assert!(
        run.requests[0]
            .messages
            .iter()
            .any(|m| matches!(m,ModelMessage::Tool{tool_name,..} if tool_name=="compact_context"))
    );
    assert!(
        !run.requests[0]
            .tools
            .iter()
            .any(|t| t.name == "compact_context")
    );
    assert!(
        !run.events
            .iter()
            .any(|e| matches!(e, RunEvent::ToolCallCompleted { .. }))
    );
}

#[tokio::test]
async fn compaction_with_verification_keeps_mode_without_trusting_a_past_verdict() {
    for on in [false, true] {
        let mut config = ResolvedConfig::default();
        config.model.context_window = 68_000;
        let mut steps = vec![
            scripted_read_call("older"),
            scripted_read_call_with_total("latest", 65_000),
            finish(&format!(
                "{VALID_COMPACTION_CHECKPOINT}\nEarlier text claimed that all conditions were proved."
            )),
            finish("Model compaction fixture complete."),
        ];
        if on {
            steps.extend([
                finish(r#"{"material":true,"targets":[],"selected":["依頼"]}"#),
                finish(r#"{"checks":[],"unresolved":["No statement"]}"#),
                finish("Finished."),
            ]);
        }
        let run = run_scripted_internal_with_prior_user_and_api_key_resolver(
            config,
            steps.into_iter().map(ScriptedOutcome::Response).collect(),
            None,
            vec![],
            crate::cli::ReviewDecision::Approved,
            RunControl::new(),
            Some(Arc::new(LargeReadOutputTool {
                output_chars: 40_000,
            })),
            false,
            None,
            None,
            None,
            true,
            None,
            None,
            Some(("write hello.txt", on, &[], None)),
        )
        .await
        .unwrap();
        run.summary.unwrap();
        assert_eq!(run.requests.len(), if on { 7 } else { 4 });
        for i in [0, 1, 3] {
            assert_eq!(
                run.requests[i]
                    .tools
                    .iter()
                    .any(|t| t.name == "formal_check"),
                on
            );
        }
        assert!(
            serde_json::to_string(&run.requests[3].messages)
                .unwrap()
                .contains("all conditions were proved")
        );
        if on {
            assert!(run.requests[4].tools.is_empty());
            assert!(
                !serde_json::to_string(&run.requests[4].messages)
                    .unwrap()
                    .contains("all conditions were proved")
            );
        }
    }
}
