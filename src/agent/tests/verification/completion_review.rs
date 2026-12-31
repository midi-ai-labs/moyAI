use super::*;

const REQUEST_TEXT: &str = "案内を読んで、掲示用の文を作ってください。";
const REPORT: &str = "掲示用の文を書きました。";
const SOURCES: &[(&str, &str)] = &[("guide.md", "受付は正午までです。")];

fn read(id: &str, path: &str) -> ScriptedResponse {
    call(id, "read", json!({"path":path}))
}

fn write(path: &str) -> ScriptedResponse {
    call(
        "save",
        "write",
        json!({"path":path,"content":"受付は正午までです。\n"}),
    )
}

fn work() -> Vec<ScriptedResponse> {
    vec![
        read("source", "guide.md"),
        write("notice.md"),
        reply(REPORT),
    ]
}

pub(super) fn review_input(request: &ChatRequest) -> Option<Value> {
    request.messages.iter().find_map(|m| {
        let ModelMessage::Agent { content } = m else {
            return None;
        };
        let value: Value = serde_json::from_str(content).ok()?;
        value.get("提出前の見直し（自動生成）").cloned()
    })
}

fn assert_review_message(before: &ChatRequest, review: &ChatRequest) -> Value {
    use crate::llm::responses::{ResponsesRequestOptions, to_responses_request};

    assert!(before.system_prompt == review.system_prompt);
    let wire = |request: &ChatRequest| {
        to_responses_request(request, ResponsesRequestOptions::from_request(request)).unwrap()
    };
    let before = wire(before);
    let after = wire(review);
    assert!(before["instructions"] == after["instructions"]);

    let guidance = include_str!("../../../../assets/prompts/completion-review.md").trim();
    assert!(!after["instructions"].as_str().unwrap().contains(guidance));
    let data = review_input(review).unwrap();
    assert_eq!(data["指示"], guidance);
    data
}

fn reviews(run: &ScriptedRun) -> usize {
    run.events.iter().filter(|e| matches!(e,
        RunEvent::RecoverableRuntimeFeedback {feedback, ..} if feedback.is_answer_follow_up()
    )).count()
}

#[tokio::test]
async fn reopens_an_unchanged_source_once_and_keeps_both_answers() {
    let mut steps = work();
    steps.extend([
        read("again", "guide.md"),
        read("actual", "notice.md"),
        call(
            "revise",
            "write",
            json!({"path":"notice.md","content":"お知らせ　受付は正午までです。\n"}),
        ),
        read("revised", "notice.md"),
        reply("確認できました。"),
    ]);
    let run = exercise_files(REQUEST_TEXT, false, SOURCES, steps).await;
    assert_eq!(
        run.summary.as_ref().unwrap().status(),
        SessionStatus::Completed
    );
    assert_eq!(reviews(&run), 1);
    assert!(run.requests[..3].iter().all(|r| review_input(r).is_none()));
    let data = assert_review_message(&run.requests[2], &run.requests[3]);
    assert_eq!(data["元の依頼"], REQUEST_TEXT);
    assert_eq!(
        data["読み取った資料（作業フォルダー基準）"]["パス"],
        json!(["guide.md"])
    );
    assert_eq!(
        data["変更したファイル（移動前・削除を含む）"]["パス"],
        json!(["notice.md"])
    );
    assert_eq!(
        review_input(run.requests.last().unwrap()).as_ref(),
        Some(&data)
    );
    assert_eq!(run.summary.as_ref().unwrap().change_count(), 2);
    let history = run
        .store
        .protocol_event_store()
        .list_history_items_for_session(run.session_id)
        .unwrap();
    let answers = history
        .iter()
        .filter_map(|item| match &item.payload {
            HistoryItemPayload::AssistantMessage { content, .. } => Some(content_text(content)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(answers, [REPORT, "確認できました。"]);
    assert_eq!(
        history
            .iter()
            .filter(|item| matches!(
                item.payload,
                HistoryItemPayload::UserTurn { .. } | HistoryItemPayload::SteerTurn { .. }
            ))
            .count(),
        1
    );
    assert!(ledger(&run).is_empty());
}

#[tokio::test]
async fn answers_read_only_write_only_failed_reads_and_single_file_edits_are_not_reviewed() {
    for steps in [
        vec![reply("返事です。")],
        vec![read("r", "guide.md"), reply("正午までです。")],
        vec![write("notice.md"), reply(REPORT)],
        vec![read("r", "missing.md"), write("notice.md"), reply(REPORT)],
        vec![read("r", "./guide.md"), write("guide.md"), reply(REPORT)],
    ] {
        let run = exercise_files(REQUEST_TEXT, false, &[("guide.md", "受付案内")], steps).await;
        let summary = run.summary.as_ref().unwrap();
        assert_eq!(summary.status(), SessionStatus::Completed);
        assert_eq!(reviews(&run), 0);
        if run.requests.len() == 3 {
            assert_eq!(summary.change_count(), 1);
        }
    }
}

#[tokio::test]
async fn a_previous_request_is_not_a_source_for_a_new_single_file_edit() {
    let before = exercise_files(
        "案内を読んでください。",
        false,
        &[("guide.md", "案内"), ("notice.md", "掲示")],
        vec![read("previous", "guide.md"), reply("読みました。")],
    )
    .await;
    let after = exercise_turn(
        "掲示だけ更新してください。",
        false,
        &[],
        vec![read("now", "notice.md"), write("notice.md"), reply(REPORT)],
        Some(&before),
    )
    .await;
    assert_eq!(after.summary.as_ref().unwrap().change_count(), 1);
    assert_eq!(reviews(&after), 0);
}

async fn scripted(
    outcomes: Vec<ScriptedOutcome>,
    control: RunControl,
    goal: Option<(&str, ThreadGoalStatus, Option<i64>)>,
    steers: Vec<SteerTurn>,
    shared: Option<shared::SharedRunContext>,
) -> ScriptedRun {
    let mut config = ResolvedConfig::default();
    config.permissions.access_mode = AccessMode::AutoReview;
    run_scripted_internal_with_prior_user_and_api_key_resolver(
        config,
        outcomes,
        goal,
        steers,
        crate::cli::ReviewDecision::Approved,
        control,
        None,
        false,
        None,
        None,
        None,
        true,
        None,
        shared,
        Some((REQUEST_TEXT, false, SOURCES, None)),
    )
    .await
    .unwrap()
}

fn outcomes() -> Vec<ScriptedOutcome> {
    work().into_iter().map(ScriptedOutcome::Response).collect()
}

#[tokio::test]
async fn goal_and_waiting_for_an_answer_take_priority() {
    let goal = scripted(
        outcomes(),
        RunControl::new(),
        Some(("掲示を作る", ThreadGoalStatus::Active, None)),
        vec![],
        None,
    )
    .await;
    assert_eq!(goal.requests.len(), 3);
    assert_eq!(reviews(&goal), 0);
    assert_eq!(goal.summary.unwrap().status(), SessionStatus::Completed);
    let mut steps = work();
    steps.pop();
    steps.extend([consult("ask"), reply(QUESTION)]);
    let waiting = exercise_files(REQUEST_TEXT, true, SOURCES, steps).await;
    assert!(waiting.summary.as_ref().unwrap().waits_for_user());
    assert_eq!(reviews(&waiting), 0);
    assert_eq!(ledger(&waiting)[0]["requests"], json!([]));
}

#[tokio::test]
async fn shared_jobs_do_not_enter_the_main_conversation_review() {
    let run = scripted(
        outcomes(),
        RunControl::new(),
        None,
        vec![],
        Some(shared_project_test_context("")),
    )
    .await;
    assert_eq!(run.requests.len(), 3);
    assert_eq!(run.summary.as_ref().unwrap().change_count(), 1);
    assert_eq!(reviews(&run), 0);
}

#[tokio::test]
async fn connection_loss_even_after_reopening_preserves_the_committed_report() {
    for reopen in [false, true] {
        let mut script = outcomes();
        if reopen {
            script.push(ScriptedOutcome::Response(read("check", "guide.md")));
        }
        script.push(ScriptedOutcome::Error(LlmError::Io(
            std::io::ErrorKind::ConnectionReset.into(),
        )));
        let run = scripted(script, RunControl::new(), None, vec![], None).await;
        let history = run
            .store
            .protocol_event_store()
            .list_history_items_for_session(run.session_id)
            .unwrap();
        let answer = history
            .iter()
            .find_map(|item| match &item.payload {
                HistoryItemPayload::AssistantMessage {
                    response_id,
                    content,
                    ..
                } if content_text(content) == REPORT => Some(*response_id),
                _ => None,
            })
            .unwrap();
        let summary = run.summary.as_ref().unwrap();
        assert_eq!(summary.status(), SessionStatus::Completed);
        assert_eq!(summary.final_response_id(), Some(answer));
        assert!(run.events.iter().any(
            |e| matches!(e, RunEvent::RecoverableRuntimeFeedback{feedback,..}
            if *feedback == crate::session::DurableRuntimeFeedback::review_incomplete())
        ));
    }
}

#[tokio::test]
async fn stop_during_review_is_not_a_success() {
    let control = RunControl::new();
    let mut script = outcomes();
    script.push(ScriptedOutcome::UserStop(control.clone()));
    let run = scripted(script, control, None, vec![], None).await;
    assert_eq!(reviews(&run), 1);
    assert_eq!(run.summary.unwrap().status(), SessionStatus::Cancelled);
}

fn report_usage(step: &mut ScriptedResponse, total: u32) {
    step.events.push(LlmEvent::Finished {
        finish_reason: step.finish_reason,
        usage: Some(TokenUsage {
            prompt_tokens: total - 100,
            completion_tokens: 100,
            total_tokens: total,
            reasoning_tokens: None,
        }),
    });
}

#[tokio::test]
async fn failed_compaction_at_the_limit_during_review_keeps_the_completed_answer() {
    let mut steps = work();
    report_usage(
        &mut steps[2],
        ResolvedConfig::default().model.context_window,
    );
    let mut script: Vec<_> = steps.into_iter().map(ScriptedOutcome::Response).collect();
    script.push(ScriptedOutcome::Error(LlmError::Io(
        std::io::ErrorKind::ConnectionReset.into(),
    )));
    let run = scripted(script, RunControl::new(), None, vec![], None).await;
    assert_eq!(run.requests.len(), 4);
    assert!(
        run.requests[3].tools.is_empty(),
        "only the compaction request"
    );
    assert_eq!(
        run.summary.as_ref().unwrap().status(),
        SessionStatus::Completed
    );
    assert_eq!(reviews(&run), 1);
    assert!(run.events.iter().any(
        |e| matches!(e, RunEvent::RecoverableRuntimeFeedback{feedback,..}
        if *feedback == crate::session::DurableRuntimeFeedback::review_incomplete())
    ));
}

#[tokio::test]
async fn compaction_and_a_correction_keep_original_request_and_source() {
    let correction = "末尾に受付の場所も記載してください。";
    let steer = SteerTurn {
        expected_turn_id: TurnId::new(),
        items: vec![UserInputItem::Text {
            text: correction.into(),
        }],
        additional_context: Default::default(),
        client_user_message_id: None,
    };
    let mut steps = work();
    // A short read alone cannot free enough space for the checkpoint.
    // Put the larger edit before the last (retained) tool round as well.
    steps[1] = call(
        "save",
        "write",
        json!({"path":"notice.md","content":"受付は正午までです。\n".repeat(350)}),
    );
    steps.insert(2, call("time", "current_time", json!({})));
    let total = ResolvedConfig::default().model.context_window * 91 / 100;
    report_usage(&mut steps[2], total);
    steps.insert(3, reply("掲示用の文を作成中。"));
    steps.push(reply("追加を含めて確認しました。"));
    let run = scripted(
        steps.into_iter().map(ScriptedOutcome::Response).collect(),
        RunControl::new(),
        None,
        vec![steer],
        None,
    )
    .await;
    assert_eq!(
        run.summary.as_ref().unwrap().status(),
        SessionStatus::Completed
    );
    assert_eq!(reviews(&run), 1);
    let last = run.requests.last().unwrap();
    assert!(
        last.messages
            .iter()
            .any(context_manager::is_semantic_compaction_message)
    );
    assert!(
        !last
            .messages
            .iter()
            .any(|m| matches!(m,ModelMessage::Tool{tool_name,..} if matches!(tool_name.as_str(),"read"|"write")))
    );
    let data = review_input(last).unwrap();
    assert_eq!(data["元の依頼"], REQUEST_TEXT);
    assert_eq!(data["途中の追加・訂正（時系列）"], correction);
    assert!(data.to_string().contains("guide.md") && data.to_string().contains("notice.md"));
}

#[tokio::test]
async fn verification_and_review_share_one_follow_up_without_a_counterexample() {
    let mut steps = work();
    steps.extend([
        scope(json!(["./guide.md", "./notice.md"]), json!([])),
        batch(json!([])),
        read("again", "guide.md"),
        read("actual", "notice.md"),
        reply("掲示を確認しました。"),
    ]);
    let run = exercise_files(REQUEST_TEXT, true, SOURCES, steps).await;
    assert_eq!(
        run.summary.as_ref().unwrap().status(),
        SessionStatus::Completed
    );
    assert_eq!(reviews(&run), 1);
    assert_eq!(follow_ups(&run), 0);
    assert_review_message(&run.requests[2], &run.requests[5]);
    let rows = ledger(&run);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["incomplete"], false);
    assert_eq!(rows[0]["requests"].as_array().unwrap().len(), 2);
}
