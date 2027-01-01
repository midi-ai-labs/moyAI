use super::*;
use serde_json::json;

mod completion_review;

fn reply(text: &str) -> ScriptedResponse {
    ScriptedResponse {
        events: vec![LlmEvent::TextDelta(text.to_owned())],
        finish_reason: FinishReason::Stop,
    }
}

fn call(id: &str, tool: &str, args: Value) -> ScriptedResponse {
    ScriptedResponse {
        events: vec![
            LlmEvent::ToolCallStart {
                call_id: id.into(),
                tool_name: tool.into(),
            },
            LlmEvent::ToolCallArgsDelta {
                call_id: id.into(),
                delta: args.to_string(),
            },
        ],
        finish_reason: FinishReason::ToolCall,
    }
}

async fn exercise(enabled: bool, responses: Vec<ScriptedResponse>) -> ScriptedRun {
    exercise_prompt("店内のお知らせを作ってください。", enabled, responses).await
}

async fn exercise_prompt(
    instruction: &str,
    enabled: bool,
    responses: Vec<ScriptedResponse>,
) -> ScriptedRun {
    exercise_files(instruction, enabled, &[], responses).await
}

async fn exercise_files(
    instruction: &str,
    enabled: bool,
    files: &[(&str, &str)],
    responses: Vec<ScriptedResponse>,
) -> ScriptedRun {
    exercise_turn(instruction, enabled, files, responses, None).await
}
async fn exercise_turn(
    instruction: &str,
    enabled: bool,
    files: &[(&str, &str)],
    responses: Vec<ScriptedResponse>,
    resume: Option<&ScriptedRun>,
) -> ScriptedRun {
    let expected = responses.len();
    let mut config = ResolvedConfig::default();
    config.permissions.access_mode = AccessMode::AutoReview;
    let run = run_scripted_internal_with_prior_user_and_api_key_resolver(
        config,
        responses
            .into_iter()
            .map(ScriptedOutcome::Response)
            .collect(),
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
        Some((instruction, enabled, files, resume)),
    )
    .await
    .unwrap();
    // An answer the run never asked for would make the assertions after it vacuous.
    assert_eq!(run.requests.len(), expected, "scripted responses");
    run
}

fn ledger(run: &ScriptedRun) -> Vec<Value> {
    let db = rusqlite::Connection::open(run.root.join(".moyai-data/moyai.sqlite3")).unwrap();
    let mut q = db
        .prepare("SELECT payload FROM verification_evidence WHERE session_id=?1 ORDER BY recorded_at_ms,turn_id")
        .unwrap();
    q.query_map([run.session_id.to_string()], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn off_has_no_verify_tool_or_ledger_or_extra_request() {
    let run = exercise(false, vec![reply("完了")]).await;
    assert_eq!(
        run.summary.as_ref().unwrap().status(),
        SessionStatus::Completed
    );
    assert_eq!(run.requests.len(), 1);
    assert!(
        !run.requests[0]
            .tools
            .iter()
            .any(|t| matches!(t.name.as_str(), "formal_check" | "verify"))
    );
    assert!(ledger(&run).is_empty());
}

#[tokio::test]
async fn explicit_request_keeps_the_ordinary_off_route() {
    let run = exercise_prompt(
        "会員条件を形式的に証明してください。",
        false,
        vec![reply("説明")],
    )
    .await;
    assert_eq!(run.summary.unwrap().status(), SessionStatus::Completed);
    assert_eq!(run.requests.len(), 1);
    assert!(
        !run.requests[0]
            .tools
            .iter()
            .any(|t| matches!(t.name.as_str(), "formal_check" | "verify"))
    );
}

#[test]
fn retired_tool_events_remain_readable_without_an_execution_alias() {
    use crate::protocol::RuntimeEventMsg;
    use crate::tool::ToolName;
    let event = |name: &str| {
        serde_json::from_value::<RuntimeEventMsg>(
            json!({"kind":"tool_lifecycle","envelope":{"call_id":ToolCallId::new(),
                "tool":name,"status":"pending","title":name}}),
        )
    };
    for (name, expected) in [
        ("verify", ToolName::Invalid),
        ("formal_check", ToolName::FormalCheck),
        ("read", ToolName::Read),
    ] {
        let RuntimeEventMsg::ToolLifecycle { envelope } = event(name).unwrap() else {
            panic!("expected tool lifecycle");
        };
        assert_eq!(envelope.tool, expected);
        assert_eq!(envelope.title, name);
        assert_eq!(ToolName::parse(name), expected);
    }
    assert!(event("unknown_action").is_err());
    assert!(serde_json::from_str::<ToolName>(r#""verify""#).is_err());
}

#[tokio::test]
async fn off_cannot_dispatch_a_guessed_verify_name() {
    let run = exercise(
        false,
        vec![
            call(
                "v",
                "verify",
                json!({"path":"a.md","condition":"入店できるか"}),
            ),
            reply("終了"),
        ],
    )
    .await;
    assert_eq!(run.summary.as_ref().unwrap().failed_tool_count(), 1);
    assert_eq!(run.requests.len(), 2);
    assert!(ledger(&run).is_empty());
}

#[tokio::test]
async fn cancellation_records_incomplete_work_and_never_starts_a_verifier() {
    let run = exercise(
        true,
        vec![ScriptedResponse {
            events: vec![],
            finish_reason: FinishReason::Cancelled,
        }],
    )
    .await;
    assert!(run.summary.is_err());
    assert_eq!(run.requests.len(), 1);
    let data = &ledger(&run)[0];
    assert_eq!(data["incomplete"], true);
    assert!(data["requests"].as_array().unwrap().is_empty());
    assert!(data["report"].as_str().unwrap().contains("未完了"));
}

// These are deterministic integration tests of the evidence boundary. The
// synthetic model outputs are never used in live quality comparisons.
#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn connection_loss_after_verification_feedback_keeps_the_completed_answer() {
    assert_feedback_failure_keeps_answer(LlmError::Io(std::io::ErrorKind::ConnectionReset.into()))
        .await;
}

#[tokio::test]
async fn missing_work_fields_go_straight_back_to_the_agent() {
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            call(
                "partial",
                "formal_check",
                json!({"operation":"check","checks":[
                    {"question":"手順は保たれるか","method":"procedure","right":{"expr":"x > 0"},
                     "inputs":["x"],"body":"x = x + 1"},
                    {"question":"両立するか","left":{"expr":"member"}}
                ]}),
            ),
            consult("pause"),
            reply(QUESTION),
        ],
    )
    .await;
    let row = &ledger(&run)[0];
    assert_eq!(row["requests"], json!([]));
    assert_eq!(row["launches"], 0);
    assert_eq!(row["evaluations"], json!([]));
    assert_eq!(run.requests.len(), 3);
    let result = last_check(&run, 1);
    assert!(!result.contains("left.expr"), "{result}");
    for field in ["procedure.inputs", "procedure.body", "method", "right.expr"] {
        assert!(result.contains(field), "{field}: {result}");
    }
    assert!(run.summary.as_ref().unwrap().waits_for_user());
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn rejection_after_verification_feedback_keeps_the_completed_answer() {
    for status in [429, 503] {
        assert_feedback_failure_keeps_answer(LlmError::ProviderRejected {
            status: Some(status),
            code: None,
            param: None,
            message: "busy".into(),
        })
        .await;
    }
}

fn draft_conflict(answer: &str) -> Value {
    check(
        (REQUEST, RULE, json!("(and member (not suspended))")),
        ("回答案", answer, json!("member")),
        "equivalent",
    )
}

fn follow_ups(run: &ScriptedRun) -> usize {
    run.events
        .iter()
        .filter(|event| {
            matches!(event, RunEvent::RecoverableRuntimeFeedback { feedback, .. }
                if feedback.is_verification_follow_up())
        })
        .count()
}

#[tokio::test]
async fn a_check_without_a_counterexample_keeps_the_first_answer_as_the_last() {
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            reply("登録者が対象です。"),
            scope(json!([REQUEST, "回答案"]), json!([])),
            batch(json!([])),
        ],
    )
    .await;
    assert_eq!(run.requests.len(), 3);
    assert_eq!(
        run.summary.as_ref().unwrap().status(),
        SessionStatus::Completed
    );
    assert_eq!(follow_ups(&run), 0);
    assert!(run.events.iter().any(|event| matches!(event,
        RunEvent::RecoverableRuntimeFeedback { feedback, .. }
            if feedback.public_message.starts_with("形式検証の結果"))));
}

fn verification_result(run: &ScriptedRun) -> &str {
    run.events
        .iter()
        .find_map(|event| match event {
            RunEvent::RecoverableRuntimeFeedback { feedback, .. }
                if feedback.public_message.starts_with("形式検証の結果") =>
            {
                Some(feedback.public_message.as_str())
            }
            _ => None,
        })
        .expect("the result reaches the user")
}

async fn assert_feedback_failure_keeps_answer(error: LlmError) {
    let answer = "登録者が対象です。";
    let mut config = ResolvedConfig::default();
    config.permissions.access_mode = AccessMode::AutoReview;
    let run = run_scripted_internal_with_prior_user_and_api_key_resolver(
        config,
        vec![
            ScriptedOutcome::Response(reply(answer)),
            ScriptedOutcome::Response(scope(json!([REQUEST, "回答案"]), json!([]))),
            ScriptedOutcome::Response(batch(json!([draft_conflict(answer)]))),
            ScriptedOutcome::Error(error),
        ],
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
        Some((RULE, true, &[], None)),
    )
    .await
    .unwrap();
    assert_eq!(run.requests.len(), 4);
    let history = run
        .store
        .protocol_event_store()
        .list_history_items_for_session(run.session_id)
        .unwrap();
    let complete = history
        .iter()
        .find_map(|item| match &item.payload {
            HistoryItemPayload::AssistantMessage {
                response_id,
                content,
                ..
            } if content_text(content) == answer => Some(*response_id),
            _ => None,
        })
        .expect("original answer was committed");
    let summary = run
        .summary
        .as_ref()
        .expect("verification follow-up is optional");
    assert_eq!(summary.status(), SessionStatus::Completed);
    assert_eq!(summary.final_response_id(), Some(complete));
    let data = &ledger(&run)[0];
    assert_eq!(data["incomplete"], true);
    assert!(run.events.iter().any(|event| matches!(event,
        RunEvent::RecoverableRuntimeFeedback { feedback, .. }
            if feedback.public_message.contains("形式検証") && feedback.public_message.contains("未完了")
    )));
}

fn scope(selected: Value, targets: Value) -> ScriptedResponse {
    reply(&json!({"material":true,"targets":targets,"selected":selected}).to_string())
}

fn batch(checks: Value) -> ScriptedResponse {
    reply(&json!({"checks":checks,"unresolved":[]}).to_string())
}

fn check(left: (&str, &str, Value), right: (&str, &str, Value), method: &str) -> Value {
    json!({"question":"処理の対象は同じか","interpretation":"登録済みを member、休会中を suspended とした。",
    "left":{"sources":[{"source":left.0,"quote":left.1}],"expr":left.2},
    "right":{"sources":[{"source":right.0,"quote":right.1}],"expr":right.2},"method":method})
}

const REQUEST: &str = "依頼";
const RULE: &str = "登録済みの人が対象です。休会中は対象外です。";
const SCREEN: &str = "return member";
const SCRIPT: &str = "def eligible(member, suspended):\n    return member\n";
const DOC: &str = "./案内.md";
const FILE: &str = "./screen.py";
fn relationship() -> Value {
    check(
        (DOC, RULE, json!("(and member (not suspended))")),
        (FILE, SCREEN, json!("member")),
        "equivalent",
    )
}

#[tokio::test]
async fn greeting_is_not_a_reason_to_search_the_workspace() {
    let run = exercise_prompt(
        "こんにちは",
        true,
        vec![
            reply("こんにちは。"),
            reply(r#"{"material":false,"targets":[],"selected":[]}"#),
        ],
    )
    .await;
    assert_eq!(run.requests.len(), 2);
    let evidence = &ledger(&run)[0];
    assert_eq!(evidence["launches"], 0);
    assert_eq!(evidence["scope"]["material"], false);
    assert!(evidence["documents"].as_array().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn unnamed_documents_reach_the_solver_and_feedback_is_not_a_user_turn() {
    let run = exercise_files(
        "利用者向けの案内を作ってください。",
        true,
        &[("案内.md", RULE), ("screen.py", SCRIPT)],
        vec![
            call("r1", "read", json!({"path":"案内.md"})),
            call("r2", "read", json!({"path":"screen.py"})),
            reply("案内をまとめました。"),
            scope(json!([DOC, FILE]), json!([])),
            batch(json!([relationship()])),
            reply("休会中の扱いが異なるため、案内に注意を添えました。"),
        ],
    )
    .await;
    assert_eq!(
        run.summary.as_ref().unwrap().status(),
        SessionStatus::Completed
    );
    assert_eq!(follow_ups(&run), 1);
    let e = &ledger(&run)[0];
    assert_eq!(e["documents"].as_array().unwrap().len(), 2, "{e}");
    let result = &e["evaluations"][0]["result"];
    assert_eq!(result["status"], "counterexample", "{e}");
    assert_eq!(result["example"]["right_only"]["suspended"], 1);
    assert_eq!(result["example"]["right_only"]["member"], 1);
    let last = &run.requests.last().unwrap().messages;
    let question = e["evaluations"][0]["check"]["question"].as_str().unwrap();
    assert!(last.iter().any(|m| {
        matches!(m, ModelMessage::Agent{content}
            if content.contains(question) && content.contains("反例"))
    }));
    for m in last {
        match m {
            ModelMessage::User { content } => {
                assert_eq!(content, "利用者向けの案内を作ってください。")
            }
            ModelMessage::Developer { content } | ModelMessage::Assistant { content } => {
                assert!(!content.contains(question))
            }
            _ => {}
        }
    }
    assert_eq!(e["requests"].as_array().unwrap().len(), 2);
}

fn pasted() -> Value {
    check(
        (
            REQUEST,
            "休会中は対象外",
            json!("(and member (not suspended))"),
        ),
        (REQUEST, "登録済み", json!("member")),
        "consistent",
    )
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn compaction_keeps_verdict_and_limits_without_an_assistant_ledger() {
    let mut hypothesis = pasted();
    hypothesis["question"] = json!("休会の扱いは同じか");
    hypothesis["right"]["sources"][0]["quote"] = json!("原文にない引用");
    let run = exercise_files(
        RULE,
        true,
        &[("案内.md", RULE)],
        vec![
            call(
                "check",
                "formal_check",
                json!({"operation":"check","checks":[pasted(),hypothesis]}),
            ),
            {
                let mut read = call("inspect", "read", json!({"path":"案内.md"}));
                let total = ResolvedConfig::default().model.context_window;
                read.events.push(LlmEvent::Finished {
                    finish_reason: FinishReason::ToolCall,
                    usage: Some(TokenUsage {
                        prompt_tokens: total - 100,
                        completion_tokens: 100,
                        total_tokens: total,
                        reasoning_tokens: None,
                    }),
                });
                read
            },
            reply("案内の準備中。"),
            reply("お知らせです。"),
        ],
    )
    .await;
    let row = &ledger(&run)[0];
    assert_eq!(row["evaluations"].as_array().unwrap().len(), 1);
    assert!(last_check(&run, 1).contains("原文にない引用"));
    let messages = &run.requests[3].messages;
    assert!(
        messages
            .iter()
            .any(context_manager::is_semantic_compaction_message),
        "{messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|m| matches!(m, ModelMessage::Tool {tool_name,..} if tool_name == "formal_check"))
    );
    assert!(!messages.iter().any(|m| matches!(m, ModelMessage::Assistant {content} if content.contains("検査記録") || content.contains("両立する例"))));
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, ModelMessage::Agent {content} if
        content.contains("処理の対象は同じか") && content.contains("両立する例")
        && content.contains("休会の扱いは同じか") && content.contains("未確認")
        && !content.contains("原文にない引用")))
    );
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn an_early_check_of_pasted_material_is_not_repeated_on_finish() {
    let run = exercise_prompt(
        &format!("お知らせを作ってください。\n{RULE}"),
        true,
        vec![
            call(
                "q",
                "formal_check",
                json!({"operation":"check","checks":[{"question":"処理の対象は同じか"}]}),
            ),
            call(
                "corrected",
                "formal_check",
                json!({"operation":"check","checks":[pasted()]}),
            ),
            reply("お知らせです。"),
        ],
    )
    .await;
    let data = &ledger(&run)[0];
    assert_eq!(
        run.summary.as_ref().unwrap().status(),
        SessionStatus::Completed
    );
    assert_eq!(
        data["evaluations"][0]["result"]["status"], "compatible",
        "{data}"
    );
    assert_eq!(data["requests"], json!([]));
    assert!(last_check(&run, 1).contains("left.expr"));
    assert_eq!(run.requests.len(), 3);
    assert!(
        run.requests
            .last()
            .unwrap()
            .messages
            .iter()
            .any(|m| matches!(m,ModelMessage::Tool{result,..} if result.contains("両立")))
    );
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn changed_artifact_closes_old_evidence_and_is_checked_again() {
    let mut revised = relationship();
    revised["right"]["expr"] = json!("(not (or (not member) suspended))");
    revised["right"]["sources"][0]["quote"] = json!("return not (not member or suspended)");
    let run=exercise_files("会員画面を更新してください。",true,&[("案内.md",RULE)],vec![
        call("r","read",json!({"path":"案内.md"})),
        call("a","write",json!({"path":"screen.py","content":SCRIPT})),
        reply("更新しました。"),scope(json!([DOC,FILE]),json!([])),batch(json!([relationship()])),
        call("b","apply_patch",json!({"patch_text":"*** Begin Patch\n*** Update File: screen.py\n@@\n-    return member\n+    return not (not member or suspended)\n*** End Patch"})),
        reply("修正しました。"),scope(json!([DOC,FILE]),json!([])),batch(json!([revised]))
    ]).await;
    assert_eq!(follow_ups(&run), 1);
    assert!(completion_review::review_input(&run.requests[5]).is_some());
    let data = &ledger(&run)[0];
    assert_eq!(
        data["evaluations"][0]["result"]["status"], "proved",
        "{data}"
    );
    assert_eq!(data["evaluations"].as_array().unwrap().len(), 1);
    let old = data["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["kind"] == "superseded")
        .unwrap();
    assert_eq!(old["evaluation"]["result"]["status"], "counterexample");
    let report = data["report"].as_str().unwrap();
    assert!(report.contains("変更前の検査結果"));
    assert!(!report.contains("再検査は未確認"));
    assert_ne!(
        old["evaluation"]["references"][1]["hash"],
        data["evaluations"][0]["references"][1]["hash"]
    );
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn changed_draft_without_new_verdict_reports_the_old_check_separately() {
    let first = check(
        (REQUEST, RULE, json!("(and member (not suspended))")),
        ("回答案", "登録者が対象です", json!("member")),
        "equivalent",
    );
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            reply("登録者が対象です。"),
            scope(json!([REQUEST, "回答案"]), json!([])),
            batch(json!([first])),
            reply("休会していない登録者が対象です。"),
            scope(json!([REQUEST, "回答案"]), json!([])),
            batch(json!([])),
        ],
    )
    .await;
    let data = &ledger(&run)[0];
    assert!(data["launches"].as_u64().unwrap() > 0);
    assert!(data["evaluations"].as_array().unwrap().is_empty());
    let report = data["report"].as_str().unwrap();
    assert!(report.contains("変更前の検査結果"));
    assert!(report.contains("変更後の再検査は未確認"));
    assert!(!report.contains("形式検証の実施を確認できません"));
    // The user can still read what sent the agent back, marked as an earlier finding.
    let shown = verification_result(&run);
    assert_eq!(shown.matches("答え直す前に見つかった反例").count(), 1);
    assert!(
        shown.contains("反例") && shown.contains("suspended="),
        "{shown}"
    );
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn every_explicit_target_needs_its_own_evaluation_and_a_relation_needs_both_sides() {
    for complete in [true, false] {
        let targets = json!([{"quote":"会員条件","sources":[DOC],"relation":false},
            {"quote":"画面と案内の整合性","sources":[DOC,FILE],"relation":true}]);
        let mut first = pasted();
        first["target"] = json!(0);
        for key in ["left", "right"] {
            first[key]["sources"][0]["source"] = json!(DOC);
        }
        let mut second = if complete {
            relationship()
        } else {
            first.clone()
        };
        second["target"] = json!(1);
        let mut steps = vec![
            call("r1", "read", json!({"path":"案内.md"})),
            call("r2", "read", json!({"path":"screen.py"})),
            reply("調べました。"),
            scope(json!([FILE, DOC]), targets),
            batch(json!([first, second])),
        ];
        if complete {
            // Only the comparison of both sides finds a counterexample to answer.
            steps.push(reply("結果をお伝えします。"));
        }
        let run = exercise_files(
            "会員条件と画面と案内の整合性を確かめてください。",
            true,
            &[("案内.md", RULE), ("screen.py", SCRIPT)],
            steps,
        )
        .await;
        let e = &ledger(&run)[0];
        assert_eq!(
            e["evaluations"].as_array().unwrap().len(),
            if complete { 2 } else { 1 },
            "{e}"
        );
        assert_eq!(
            e["report"]
                .as_str()
                .unwrap()
                .contains("未実施　「画面と案内の整合性」"),
            !complete,
            "{e}"
        );
        let request = &run.requests[4];
        let ModelMessage::User { content } = &request.messages[0] else {
            panic!()
        };
        let input: Value = serde_json::from_str(content).unwrap();
        assert_eq!(input["targets"].as_array().unwrap().len(), 2);
        assert_eq!(input["targets"][1]["id"], 1);
    }
}

async fn read_policy_in_parts(parts: &[(usize, usize)], finds_conflict: bool) -> ScriptedRun {
    let mut steps = Vec::new();
    for (i, (offset, limit)) in parts.iter().enumerate() {
        steps.push(call(
            &format!("r{i}"),
            "read",
            json!({
                "path":"案内.md", "offset":offset, "limit":limit
            }),
        ));
    }
    steps.extend([
        reply("案内を整理しました。"),
        scope(json!([DOC]), json!([])),
        batch(json!([check(
            (DOC, "登録済みの方", json!("member")),
            (DOC, "退会した方を除く", json!("(and member (not closed))")),
            "equivalent",
        )])),
    ]);
    if finds_conflict {
        steps.push(reply("確認した範囲を示します。"));
    }
    exercise_files(
        "入場の案内を整理してください。",
        true,
        &[(
            "案内.md",
            "入場\n登録済みの方\n\n退会した方を除く\nお問い合わせ\n",
        )],
        steps,
    )
    .await
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn consecutive_reads_keep_visible_evidence_in_both_directions() {
    for parts in [&[(1, 3), (4, 1)][..], &[(4, 2), (3, 2), (2, 1)][..]] {
        let run = read_policy_in_parts(parts, true).await;
        let row = &ledger(&run)[0];
        let e = &row["evaluations"][0];
        assert_eq!(e["result"]["status"], "counterexample", "{}", row["report"]);
        assert_eq!(e["references"][0]["line"], 2);
        assert_eq!(e["references"][1]["line"], 4);
        assert_eq!(row["documents"][0]["partial"], true);
    }
}

#[tokio::test]
async fn separated_reads_do_not_expose_the_intervening_text() {
    let run = read_policy_in_parts(&[(1, 1), (4, 2)], false).await;
    assert_eq!(ledger(&run)[0]["evaluations"], json!([]));
    for request in &run.requests {
        for message in &request.messages {
            assert!(
                !matches!(message, ModelMessage::User{content} if content.contains("登録済みの方"))
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn an_unobserved_quote_allows_only_a_conditional_hint_during_completion() {
    let run = exercise_files(
        "利用規約をまとめてください。",
        true,
        &[("案内.md", "入会の案内\n休会中は対象外\n")],
        vec![
            call("r", "read", json!({"path":"案内.md","limit":1})),
            reply("まとめました。"),
            scope(json!([DOC]), json!([])),
            batch(json!([check(
                (DOC, "入会の案内", json!("entry")),
                (DOC, "休会中", json!("suspended")),
                "consistent"
            )])),
        ],
    )
    .await;
    let e = &ledger(&run)[0];
    assert_eq!(e["documents"][0]["partial"], true, "{e}");
    assert!(e["launches"].as_u64().unwrap() > 0);
    assert!(e["evaluations"].as_array().unwrap().is_empty());
    let report = e["report"].as_str().unwrap();
    assert!(report.contains("資料との対応は未確認") && report.contains("両立する例"));
    assert!(
        e["report"]
            .as_str()
            .unwrap()
            .contains("実施を確認できません")
    );
    for r in &run.requests {
        for m in &r.messages {
            assert!(!matches!(m,ModelMessage::User{content} if content.contains("休会中")));
        }
    }
}

fn consult(id: &str) -> ScriptedResponse {
    call(
        id,
        "formal_check",
        json!({"operation":"consult","decision":"告知先","impact":"どちらに掲載するかで告知対象が変わる"}),
    )
}
fn continuation() -> Value {
    json!({"kind":"continue","ref":"q1","quote":"後者","change":"登録者のみに知らせる","affected":[]})
}
const QUESTION: &str = "掲載先は未定です。全員向けと登録者向けのどちらにしますか？";
async fn ask_first() -> ScriptedRun {
    let run = exercise_prompt(RULE, true, vec![consult("ask"), reply(QUESTION)]).await;
    assert!(run.summary.as_ref().unwrap().waits_for_user());
    let rows = ledger(&run);
    assert_eq!(rows[0]["version"], 4);
    assert_eq!(rows[0]["launches"], 0);
    assert!(rows[0]["requests"].as_array().unwrap().is_empty());
    assert!(rows[0]["consultation"]["answer"].is_string());
    assert!(!rows[0].to_string().contains(QUESTION));
    assert_eq!(run.requests.len(), 2);
    assert!(run.requests[1].messages.iter().any(|m|matches!(m,ModelMessage::Tool{tool_name,result,..} if tool_name=="formal_check"&&result.contains("受理しました"))));
    run
}
fn schema(req: &ChatRequest) -> &Value {
    &req.tools
        .iter()
        .find(|t| t.name == "formal_check")
        .unwrap()
        .input_schema
}

#[tokio::test]
async fn consultation_is_offered_only_until_answered_even_across_an_unrelated_turn() {
    let initial = ask_first().await;
    assert!(schema(&initial.requests[0])["properties"]["reply"].is_null());
    let other = exercise_turn(
        "こんにちは",
        true,
        &[],
        vec![
            reply("こんにちは"),
            reply(r#"{"reply":{"kind":"new"},"material":false,"targets":[],"selected":[]}"#),
        ],
        Some(&initial),
    )
    .await;
    assert!(other.summary.is_ok());
    assert!(schema(&other.requests[0])["properties"]["reply"].is_object());
    let cancel=exercise_turn("この告知は取り下げます",true,&[],vec![reply("わかりました。"),reply(r#"{"reply":{"kind":"withdraw","ref":"q1","quote":"取り下げます"},"material":false,"targets":[],"selected":[]}"#)],Some(&other)).await;
    assert!(cancel.summary.is_ok());
    let rows = ledger(&cancel);
    assert_eq!(rows.len(), 3);
    assert!(rows[1]["binding"].is_null());
    assert_eq!(rows[2]["binding"]["call"], rows[0]["consultation"]["call"]);
    assert_eq!(rows[2]["launches"], 0);
    let new = exercise_turn(
        "こんにちは",
        true,
        &[],
        vec![
            reply("こんにちは"),
            reply(r#"{"material":false,"targets":[],"selected":[]}"#),
        ],
        Some(&cancel),
    )
    .await;
    assert!(schema(&new.requests[0])["properties"]["reply"].is_null());
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn relative_source_spelling_preserves_the_document_and_its_relationship() {
    let mut pair = relationship();
    pair["target"] = json!(0);
    pair["left"]["sources"][0]["source"] = json!("案内.md");
    pair["right"]["sources"][0]["source"] = json!(r".\screen.py");
    let targets = json!([{"quote":"案内と実装","sources":["案内.md",FILE],"relation":true}]);
    let run = exercise_files(
        "案内と実装を見比べてください。",
        true,
        &[("案内.md", RULE), ("screen.py", SCRIPT)],
        vec![
            call("r1", "read", json!({"path":"案内.md"})),
            call("r2", "read", json!({"path":"screen.py"})),
            reply("照合結果です。"),
            scope(json!(["案内.md", "screen.py"]), targets),
            batch(json!([pair])),
            reply("休会中の利用者の扱いが違います。"),
        ],
    )
    .await;
    let row = &ledger(&run)[0];
    let e = &row["evaluations"][0];
    assert_eq!(e["result"]["status"], "counterexample", "{}", row["report"]);
    assert_eq!(e["specified"]["sources"], json!([DOC, FILE]));
    assert_eq!(e["references"][0]["source"], DOC);
    assert_eq!(e["references"][1]["source"], FILE);
    assert_eq!(row["requests"].as_array().unwrap().len(), 2);
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn a_section_must_belong_to_the_named_source_and_keeps_the_other_side_of_a_relation() {
    let doc = format!("# 旧版\n{RULE}\n# 新版\n{RULE}\n");
    let query = |id: &str, source: &str, heading: &str| {
        call(
            id,
            "formal_check",
            json!({"operation":"check",
                "within":{"source":source,"markdown_heading":heading},
                "checks":[relationship()]}),
        )
    };
    let run = exercise_files(
        "新しい案内を載せてください。",
        true,
        &[("案内.md", &doc), ("screen.py", SCRIPT)],
        vec![
            call("r1", "read", json!({"path":"案内.md"})),
            call("r2", "read", json!({"path":"screen.py"})),
            query("unread", "./未読.md", "新版"),
            query("missing", DOC, "掲載条件と画面の判定"),
            query("current", "案内.md", "新版"),
            reply("休会者の扱いが異なります。"),
        ],
    )
    .await;
    let row = &ledger(&run)[0];
    assert_eq!(row["requests"], json!([]));
    assert_eq!(row["evaluations"].as_array().unwrap().len(), 1);
    let e = &row["evaluations"][0];
    assert_eq!(e["result"]["status"], "counterexample");
    assert_eq!(e["references"][0]["source"], DOC);
    assert_eq!(e["references"][0]["line"], 4);
    for i in [3, 4] {
        let hint = last_check(&run, i);
        assert!(
            hint.contains("資料との対応は未確認")
                && hint.contains("反例")
                && !hint.contains("判定1"),
            "{hint}"
        );
    }
    assert_eq!(e["references"][1]["source"], FILE);
    let report = row["report"].as_str().unwrap();
    assert!(report.contains("条件1　./案内.md 4行目"));
    assert!(report.contains("条件2　./screen.py 2行目"));
    let fields = &schema(&run.requests[0])["properties"];
    assert!(fields.get("heading").is_none() && fields.get("path").is_none());
}

#[tokio::test]
async fn invalid_consultation_or_intervening_action_does_not_defer_completion() {
    for first in [
        vec![call(
            "bad",
            "formal_check",
            json!({"operation":"consult","decision":"選択"}),
        )],
        vec![consult("ok"), call("time", "current_time", json!({}))],
        vec![call("old", "verify", json!({"condition":"用件"}))],
        vec![call("old", "formal_check", json!({"condition":"用件"}))],
        vec![call(
            "old",
            "formal_check",
            json!({"operation":"check","condition":"用件","path":"file","heading":"表題"}),
        )],
    ] {
        let mut replies = first;
        replies.extend([
            reply("こんにちは"),
            reply(r#"{"material":false,"targets":[],"selected":[]}"#),
        ]);
        let run = exercise_prompt("こんにちは", true, replies).await;
        assert!(!run.summary.as_ref().unwrap().waits_for_user());
        let row = &ledger(&run)[0];
        assert!(row["consultation"].is_null());
        assert_eq!(row["requests"][0]["purpose"], "select");
        assert!(!run.requests[0].tools.iter().any(|t| t.name == "verify"));
    }
}

#[tokio::test]
async fn reply_binding_requires_a_real_user_quote_and_current_consultation() {
    let first = ask_first().await;
    for bad in [
        json!({"kind":"unclear"}),
        json!({"kind":"withdraw","ref":"q2","quote":"保留"}),
        json!({"kind":"withdraw","ref":"q1","quote":"他の発言"}),
    ] {
        let run = exercise_turn(
            "保留",
            true,
            &[],
            vec![
                reply("一旦保留します。"),
                reply(
                    &json!({"reply":bad,"material":false,"targets":[],"selected":[]}).to_string(),
                ),
            ],
            Some(&first),
        )
        .await;
        assert!(schema(&run.requests[0])["properties"]["reply"].is_object());
        assert!(ledger(&run).last().unwrap()["binding"].is_null());
    }
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn complete_claim_uses_the_same_solver_without_a_worker_and_can_inform_consultation() {
    let mut q = pasted();
    q["method"] = json!("implies");
    q["right"] = json!({"sources":[],"expr":"(not suspended)"});
    q["left"]["expr"] = json!("(and member (=> member (not suspended)))");
    let first = exercise_prompt(
        RULE,
        true,
        vec![
            call(
                "q",
                "formal_check",
                json!({"operation":"check","targets":[],"checks":[q],"unresolved":[]}),
            ),
            consult("ask"),
            reply(QUESTION),
        ],
    )
    .await;
    assert!(first.summary.as_ref().unwrap().waits_for_user());
    let data = &ledger(&first)[0];
    assert_eq!(
        data["evaluations"][0]["result"]["status"], "proved",
        "{data}"
    );
    assert_eq!(data["requests"], json!([]));
    let report = data["report"].as_str().unwrap();
    assert!(report.contains("前提　依頼 1行目"));
    assert!(report.contains("結論　引用なし"));
    let next = exercise_turn(
        "後者で",
        true,
        &[],
        vec![
            reply("登録者に知らせます。"),
            reply(
                &json!({"reply":continuation(),"material":false,"selected":[],"targets":[]})
                    .to_string(),
            ),
        ],
        Some(&first),
    )
    .await;
    let row = &ledger(&next)[1];
    assert_eq!(row["evaluations"][0]["result"]["status"], "proved", "{row}");
    assert_eq!(row["launches"], 0);
    assert!(row["binding"]["call"].is_string());
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn renewed_unchecked_consultation_returns_evidence_before_asking_again() {
    let first = ask_first().await;
    let run=exercise_turn("後者で",true,&[],vec![
        call("again","formal_check",json!({"operation":"consult","reply":continuation(),"decision":"対象者","impact":"休会中の扱い"})),
        scope(json!([REQUEST]),json!([])),batch(json!([pasted()])),reply("登録者のうち休会していない人に案内します。")
    ],Some(&first)).await;
    let data = &ledger(&run)[1];
    assert!(!run.summary.as_ref().unwrap().waits_for_user());
    assert_eq!(
        data["evaluations"][0]["result"]["status"], "compatible",
        "{data}"
    );
    assert_eq!(data["requests"].as_array().unwrap().len(), 2);
    assert!(data["consultation"].is_null());
    for req in &run.requests[1..3] {
        let messages = serde_json::to_string(&req.messages).unwrap();
        assert!(
            messages.contains(RULE) && messages.contains(QUESTION) && messages.contains("後者で")
        );
    }
    assert!(run.requests[3].messages.iter().any(|m|matches!(m,ModelMessage::Tool{result,..} if result.contains("受理していません")&&result.contains("両立"))));
}

#[tokio::test]
async fn neither_legacy_nor_current_tool_executes_on_an_ordinary_turn() {
    let run = exercise(
        false,
        vec![
            call(
                "try",
                "formal_check",
                json!({"operation":"consult","decision":"掲載","impact":"対象"}),
            ),
            reply("終了"),
        ],
    )
    .await;
    assert_eq!(run.summary.as_ref().unwrap().failed_tool_count(), 1);
    assert!(ledger(&run).is_empty());
    assert_eq!(run.requests.len(), 2);
    for req in run.requests {
        assert!(!req.system_prompt.contains("formal_check"));
        assert!(
            !req.tools
                .iter()
                .any(|t| matches!(t.name.as_str(), "verify" | "formal_check"))
        );
    }
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn partial_check_preserves_other_parts_of_the_same_specified_relation() {
    let mut first = pasted();
    first["target"] = json!(0);
    first["question"] = json!("条件が両立するか");
    let mut last = first.clone();
    last["question"] = json!("どちらも同じ対象か");
    last["method"] = json!("equivalent");
    let targets = json!([{"quote":"登録条件","relation":true,"sources":[REQUEST]}]);
    let run=exercise_prompt(&format!("登録条件について確かめてください。{RULE}"),true,vec![
        call("check","formal_check",json!({"operation":"check","targets":targets,"checks":[first],"unresolved":[{"target":0,"question":"どちらも同じ対象か","reason":"要比較"}]})),
        reply("対象がいます。"),batch(json!([last])),reply("条件に差があります。")
    ]).await;
    let e = &ledger(&run)[0];
    assert_eq!(e["evaluations"].as_array().unwrap().len(), 2, "{e}");
    assert!(e["scope"]["remaining"].is_null());
    assert_eq!(e["requests"].as_array().unwrap().len(), 1);
    let ModelMessage::User { content } = &run.requests[2].messages[0] else {
        panic!()
    };
    let pending: Value = serde_json::from_str(content).unwrap();
    assert_eq!(pending["targets"][0]["quote"], "登録条件");
    assert_eq!(pending["remaining"][0]["target"], 0);
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn hypothesis_only_is_distinguished_from_evidence_even_when_conclusion_is_quoted() {
    let mut q = pasted();
    q["method"] = json!("implies");
    q["left"] = json!({"sources":[],"expr":"(and active (=> active member))"});
    q["assumptions"] = json!([{"reason":"仮の規則","expr":"active"}]);
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            call(
                "check",
                "formal_check",
                json!({"operation":"check","targets":[],"checks":[q],"unresolved":[]}),
            ),
            reply("仮説"),
            batch(json!([pasted()])),
        ],
    )
    .await;
    let e = &ledger(&run)[0];
    assert_eq!(e["evaluations"].as_array().unwrap().len(), 1);
    assert_eq!(e["evaluations"][0]["result"]["status"], "compatible");
    let hint = last_check(&run, 1);
    assert!(hint.contains("実績には含めません") && !hint.contains("証明しました"));
}

#[tokio::test]
async fn superseded_or_aborted_consultations_are_not_candidates() {
    let first = ask_first().await;
    first
        .store
        .session_repo()
        .rollback_session_transaction(first.session_id, 1)
        .await
        .unwrap();
    let next = exercise_turn(
        "こんにちは",
        true,
        &[],
        vec![
            reply("どうも"),
            reply(r#"{"material":false,"targets":[],"selected":[]}"#),
        ],
        Some(&first),
    )
    .await;
    assert!(next.summary.is_ok());
    assert!(schema(&next.requests[0])["properties"]["reply"].is_null());
    let aborted = exercise(
        true,
        vec![
            consult("ask"),
            ScriptedResponse {
                events: vec![],
                finish_reason: FinishReason::Cancelled,
            },
        ],
    )
    .await;
    assert!(aborted.summary.is_err());
    assert!(ledger(&aborted)[0]["consultation"].is_null());
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn revised_premise_removes_only_affected_verdicts_and_keeps_the_actual_reply() {
    let mut second = pasted();
    second["method"] = json!("equivalent");
    let earlier=exercise_prompt(RULE,true,vec![
        call("check","formal_check",json!({"operation":"check","targets":[],"checks":[pasted(),second],"unresolved":[]})),
        consult("ask"),reply(QUESTION)
    ]).await;
    assert_eq!(
        ledger(&earlier)[0]["evaluations"].as_array().unwrap().len(),
        2
    );
    let mut linked = continuation();
    linked["affected"] = json!([2]);
    let later = exercise_turn(
        "後者で",
        true,
        &[],
        vec![
            call(
                "q",
                "formal_check",
                json!({"operation":"check","checks":[check(
                    (REQUEST, RULE, json!("registered")),
                    ("返答1", "後者", json!("notify")),
                    "consistent"
                )],"reply":linked}),
            ),
            reply("案内しました。"),
        ],
        Some(&earlier),
    )
    .await;
    let row = &ledger(&later)[1];
    assert_eq!(row["evaluations"].as_array().unwrap().len(), 2, "{row}");
    assert_eq!(row["evaluations"][0]["check"]["method"], "consistent");
    assert_eq!(row["evaluations"][1]["references"][1]["source"], "返答1");
    assert!(
        row["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "superseded" && e["number"] == 2)
    );
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn completion_feedback_survives_another_read_without_another_evaluation() {
    let mut conflict = pasted();
    conflict["method"] = json!("equivalent");
    let run = exercise_files(
        RULE,
        true,
        &[("案内.md", RULE)],
        vec![
            reply("登録者が対象です。"),
            scope(json!([REQUEST]), json!([])),
            batch(json!([conflict])),
            call("r", "read", json!({"path":"案内.md"})),
            reply("案内しました。"),
        ],
    )
    .await;
    assert!(run.summary.is_ok());
    assert_eq!(ledger(&run)[0]["requests"].as_array().unwrap().len(), 2);
    for req in &run.requests[3..] {
        assert_eq!(
            req.messages
                .iter()
                .filter(|m| matches!(m,ModelMessage::Agent{content} if content.contains("反例")))
                .count(),
            1
        );
    }
    // The finding still applies, so it is reported once, as a current result.
    assert!(!verification_result(&run).contains("答え直す前に見つかった反例"));
}

#[tokio::test]
#[ignore = "requires staged Lean and LHL"]
async fn a_refuted_procedure_survives_the_full_tool_route_without_retries_or_another_verifier() {
    let request = "先頭の一件を取り除いた後も一件以上残る想定で手順を説明してください。";
    let q = json!({"question":"残数は必ず正か","method":"procedure",
        "left":{"sources":[{"source":REQUEST,"quote":"先頭の一件を取り除いた"}],"expr":"n >= 1"},
        "right":{"sources":[{"source":REQUEST,"quote":"一件以上残る"}],"expr":"n > 0"},
        "procedure":{"inputs":["n"],"body":"n = n - 1","examples":[{"n":1}]}});
    let run = exercise_prompt(
        request,
        true,
        vec![
            call(
                "case",
                "formal_check",
                json!({"operation":"check","checks":[q]}),
            ),
            reply("一件だけなら残りはゼロです。"),
        ],
    )
    .await;
    let row = &ledger(&run)[0];
    assert_eq!(row["requests"], json!([]));
    assert_eq!(row["launches"], 1, "{row}");
    let result = row["report"].as_str().unwrap();
    assert!(
        result.contains("n=1") && result.contains("n=0") && result.contains("n = n - 1"),
        "{result}"
    );
    assert!(!result.contains("実施を確認できません"));
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn pending_work_after_seven_requests_remains_available_and_does_not_repeat_a_verdict() {
    let mut turns = vec![];
    for i in 0..8 {
        let question = format!("配布先{i}の条件は両立するか");
        let mut answer = pasted();
        answer["question"] = json!(question);
        turns.push(call(
            &format!("c{i}"),
            "formal_check",
            json!({"operation":"check","checks":[{"question":question}]}),
        ));
        turns.push(call(
            &format!("fixed{i}"),
            "formal_check",
            json!({"operation":"check","checks":[answer]}),
        ));
    }
    turns.push(reply("案内を用意しました。"));
    let run = exercise_prompt(RULE, true, turns).await;
    let row = &ledger(&run)[0];
    assert_eq!(row["requests"], json!([]));
    assert_eq!(row["evaluations"].as_array().unwrap().len(), 8);
    assert_eq!(
        row["evaluations"][7]["check"]["question"],
        "配布先7の条件は両立するか"
    );
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn a_failure_does_not_hide_an_independent_result_or_admit_retired_formats() {
    let mut bad = pasted();
    bad["right"]["expr"] = json!("(assert member)");
    let legacy = json!({"operation":"check","condition":"対象","direct":{"checks":[pasted()]}});
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            call("legacy", "formal_check", legacy),
            call(
                "current",
                "formal_check",
                json!({"operation":"check","checks":[bad,{"question":"対象"},pasted()]}),
            ),
            reply("確認できた範囲で案内します。"),
        ],
    )
    .await;
    assert!(last_check(&run, 2).contains("checks[1]"));
    let row = &ledger(&run)[0];
    assert_eq!(row["requests"], json!([]));
    assert_eq!(row["evaluations"].as_array().unwrap().len(), 1);
    assert_eq!(
        row["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "selection")
            .count(),
        1
    );
    assert!(
        row["report"]
            .as_str()
            .unwrap()
            .contains("評価できませんでした")
    );
}

#[tokio::test]
async fn a_saved_consultation_keeps_the_actual_question_but_drops_v3_evaluations() {
    let first = ask_first().await;
    let db = rusqlite::Connection::open(first.root.join(".moyai-data/moyai.sqlite3")).unwrap();
    let mut old = ledger(&first)[0].clone();
    old["version"] = json!(3);
    old["translation"] = json!("legacy");
    old["evaluations"] =
        json!([{"result":{"status":"proved"},"check":{"left":{"expr":["member"]}}}]);
    assert_eq!(
        db.execute(
            "UPDATE verification_evidence SET payload=?1 WHERE session_id=?2",
            [old.to_string(), first.session_id.to_string()]
        )
        .unwrap(),
        1
    );
    drop(db);
    let next = exercise_turn(
        "後者で",
        true,
        &[],
        vec![
            reply("登録者向けです。"),
            reply(
                &json!({"reply":continuation(),"material":true,"targets":[],"selected":[REQUEST]})
                    .to_string(),
            ),
            batch(json!([])),
        ],
        Some(&first),
    )
    .await;
    let row = &ledger(&next)[1];
    assert!(row["binding"]["call"].is_string(), "{row}");
    assert_eq!(row["evaluations"], json!([]));
    assert_eq!(row["launches"], 0);
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn newly_named_targets_are_bound_to_their_own_batch_and_keep_previous_evidence() {
    let mut q = pasted();
    q["target"] = json!(0);
    let first = json!({"operation":"check","targets":[{"quote":"登録済み","sources":[REQUEST],"relation":false}],"checks":[q]});
    q["question"] = json!("休会中と対象者の関係");
    let next = json!({"operation":"check","targets":[{"quote":"休会中","sources":[REQUEST],"relation":true}],"checks":[q]});
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            call("a", "formal_check", first),
            call("b", "formal_check", next),
            reply("調べました。"),
        ],
    )
    .await;
    let row = &ledger(&run)[0];
    assert_eq!(row["evaluations"][0]["specified"]["quote"], "登録済み");
    assert_eq!(
        row["evaluations"][1]["specified"]["quote"], "休会中",
        "{row}"
    );
    assert_eq!(row["scope"]["targets"].as_array().unwrap().len(), 2);
    assert_eq!(row["requests"], json!([]));
}

fn last_check(run: &ScriptedRun, request: usize) -> &str {
    run.requests[request]
        .messages
        .iter()
        .rev()
        .find_map(|m| match m {
            ModelMessage::Tool {
                tool_name, result, ..
            } if tool_name == "formal_check" => Some(result.as_str()),
            _ => None,
        })
        .expect("result sent to the main agent")
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn a_formula_can_inform_work_before_its_source_is_corrected() {
    let mut q = pasted();
    q["target"] = json!(0);
    q["method"] = json!("implies");
    q["left"]["expr"] = json!("(and member (=> member (not suspended)))");
    q["right"] = json!({"expr":"(not suspended)"});
    let targets = json!([{"quote":"登録済み","sources":[REQUEST],"relation":false}]);
    let mut other = q.clone();
    other["left"]["sources"][0]["source"] = json!("./未読.md");
    let run=exercise_files(RULE,true,&[("未読.md","本文を開いていない")],vec![
        call("try","formal_check",json!({"operation":"check","checks":[other],"targets":targets})),
        call("bad","formal_check",json!({"operation":"consult","decision":"範囲","impact":"記載が変わる","evidence":1})),
        call("fixed","formal_check",json!({"operation":"check","checks":[q],"targets":targets})),
        reply("登録済みで休会していない人が対象です。"),
    ]).await;
    let hint = last_check(&run, 1);
    assert!(
        hint.contains("資料との対応は未確認") && hint.contains("前提から結論が導けます"),
        "{hint}"
    );
    assert!(hint.contains("未読.md") && hint.contains("選べる出典") && hint.contains("依頼"));
    assert!(
        !hint.contains("本文を開いていない")
            && !hint.contains("証明しました")
            && !hint.contains("判定1")
    );
    assert!(last_check(&run, 2).contains("相談は受理していません"));
    let confirmed = last_check(&run, 3);
    assert!(
        confirmed.contains("証明しました") && !confirmed.contains("未読.md"),
        "{confirmed}"
    );
    let row = &ledger(&run)[0];
    assert!(row["documents"].as_array().unwrap().is_empty());
    assert_eq!(row["evaluations"].as_array().unwrap().len(), 1);
    assert_eq!(row["evaluations"][0]["references"][0]["source"], REQUEST);
    assert_eq!(row["requests"], json!([]));
    assert!(row["scope"]["remaining"].is_null());
}

#[tokio::test]
#[ignore = "requires a locally staged Z3 executable"]
async fn an_unmatched_target_is_still_pending_alongside_a_real_result() {
    let mut q = pasted();
    q["target"] = json!(0);
    q["method"] = json!("equivalent");
    q["right"]["sources"][0]["quote"] = json!("引用の誤り");
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            call(
                "q",
                "formal_check",
                json!({"operation":"check","checks":[q,pasted()],
            "targets":[{"quote":"登録済み","sources":[REQUEST],"relation":true}]}),
            ),
            reply("例外の有無を確認中です。"),
            batch(json!([])),
        ],
    )
    .await;
    let hint = last_check(&run, 1);
    assert!(
        hint.contains("資料との対応は未確認")
            && hint.contains("引用の誤り")
            && hint.contains("反例")
            && hint.contains("suspended="),
        "{hint}"
    );
    assert!(hint.contains("判定1") && !hint.contains("判定2"));
    let row = &ledger(&run)[0];
    assert_eq!(row["evaluations"].as_array().unwrap().len(), 1);
    assert_eq!(row["evaluations"][0]["result"]["status"], "compatible");
    assert_eq!(row["scope"]["remaining"][0]["target"], 0);
    assert!(
        row["report"]
            .as_str()
            .unwrap()
            .contains("未実施　「登録済み」")
    );
    assert_eq!(row["requests"].as_array().unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "requires staged Lean and LHL"]
async fn a_procedure_without_a_matching_quote_does_not_become_consultation_evidence() {
    let q = json!({"question":"残数は負にならないか","method":"procedure",
        "left":{"sources":[{"source":REQUEST,"quote":"受領のたびに一件減らす"}],"expr":"n >= 1"},
        "right":{"expr":"n >= 0"},"procedure":{"inputs":["n"],"body":"n = n - 1"}});
    let first = exercise_prompt(
        RULE,
        true,
        vec![
            call(
                "q",
                "formal_check",
                json!({"operation":"check","checks":[q]}),
            ),
            consult("ask"),
            reply(QUESTION),
        ],
    )
    .await;
    let hint = last_check(&first, 1);
    assert!(
        hint.contains("資料との対応は未確認")
            && hint.contains("終了すれば")
            && !hint.contains("証明しました"),
        "{hint}"
    );
    let rows = ledger(&first);
    assert_eq!(rows[0]["evaluations"], json!([]));
    assert!(rows[0]["report"].as_str().unwrap().contains("未実施"));
    let next = exercise_turn(
        "後者で",
        true,
        &[],
        vec![
            reply("登録者向けです。"),
            reply(
                &json!({"reply":continuation(),"material":true,"targets":[],"selected":[REQUEST]})
                    .to_string(),
            ),
            batch(json!([])),
        ],
        Some(&first),
    )
    .await;
    let row = &ledger(&next)[1];
    assert!(row["binding"]["call"].is_string());
    assert_eq!(row["evaluations"], json!([]));
    assert_eq!(row["launches"], 0);
}

#[tokio::test]
async fn an_invalid_shape_or_oversize_citation_never_starts_a_verifier() {
    let mut q = pasted();
    q["left"]["sources"][0]["quote"] = json!("z".repeat(2049));
    let mut invalid = pasted();
    invalid["left"]["sources"][0]["source"] = json!("./未読.md");
    invalid["left"]["expr"] = json!("(assert member)");
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            call(
                "text",
                "formal_check",
                json!({"operation":"check","checks":json!([pasted()]).to_string()}),
            ),
            call(
                "long",
                "formal_check",
                json!({"operation":"check","checks":[q]}),
            ),
            call(
                "invalid",
                "formal_check",
                json!({"operation":"check","checks":[invalid]}),
            ),
            consult("pause"),
            reply(QUESTION),
        ],
    );
    // Identity is read before parsing. Only this task gets a non-executable file to hash.
    let fixture = tempfile::NamedTempFile::new().unwrap();
    let run = crate::fre::Verifiers::with_test_z3(fixture.path().to_owned(), run).await;
    assert!(last_check(&run, 1).contains("expected type"));
    assert!(last_check(&run, 2).contains("上限"));
    let rejected = last_check(&run, 3);
    assert!(
        rejected.contains("評価できません")
            && rejected.contains("left.expr")
            && rejected.contains("assert")
            && !rejected.contains("式の上での帰結"),
        "{rejected}"
    );
    let row = &ledger(&run)[0];
    assert_eq!(row["launches"], 0);
    assert_eq!(row["evaluations"], json!([]));
}

#[tokio::test]
#[ignore = "requires locally staged verifiers"]
async fn optional_fields_and_current_answers_keep_the_whole_record() {
    let mut second = pasted();
    second["question"] = json!("二つ目の問い");
    second["target"] = Value::Null;
    second["assumptions"] = Value::Null;
    let proc = json!({"question":"開始条件なしの問い","method":"procedure","target":null,
        "left":{"sources":[{"source":REQUEST,"quote":"登録済み"}],"expr":null},
        "right":{"expr":"n == 2"},
        "procedure":{"inputs":[],"body":"n = 2","examples":null,"invariants":["n == 2"]}});
    let mut invalid = proc.clone();
    invalid["right"] = Value::Null;
    let mut bad = second.clone();
    bad["left"]["expr"] = json!("x = 3");
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            call(
                "omitted",
                "formal_check",
                json!({"operation":"check","checks":[invalid,bad]}),
            ),
            call(
                "single",
                "formal_check",
                json!({"operation":"check","checks":[proc],"targets":null}),
            ),
            call(
                "another",
                "formal_check",
                json!({"operation":"check","checks":[second]}),
            ),
            call(
                "again",
                "formal_check",
                json!({"operation":"check","checks":[second]}),
            ),
            reply("確認しました。"),
        ],
    )
    .await;
    let hint = last_check(&run, 1);
    assert!(hint.contains("right.expr") && hint.contains("=="), "{hint}");
    let single = last_check(&run, 2);
    assert!(
        single.contains("この入力で確認済み")
            && single.contains("末尾1件")
            && !single.contains("実績には含めません")
            && !single.contains("補う欄"),
        "{single}"
    );
    for n in [3, 4] {
        let text = last_check(&run, n);
        assert!(
            text.contains("二つ目の問い")
                && text.contains("判定2")
                && !text.contains("開始条件なしの問い")
                && !text.contains("判定1"),
            "{text}"
        );
    }
    assert_eq!(ledger(&run)[0]["evaluations"].as_array().unwrap().len(), 2);
}

#[tokio::test]
#[ignore = "requires a locally staged Lean verifier"]
async fn extra_invariants_do_not_erase_proofs_or_refutations() {
    let make = |post: &str| {
        json!({"question":post,"method":"procedure",
        "left":{"sources":[{"source":REQUEST,"quote":"登録済み"}]},
        "right":{"expr":post},"procedure":{"inputs":["x"],"body":"y = x + 1","invariants":["x >= 0"]}})
    };
    let run = exercise_prompt(
        RULE,
        true,
        vec![
            call(
                "two",
                "formal_check",
                json!({"operation":"check","checks":[make("y > x"),make("y < x")]}),
            ),
            reply("確認しました。"),
        ],
    )
    .await;
    let text = last_check(&run, 1);
    assert!(
        text.contains("証明しました")
            && text.contains("終了条件が成り立ちません")
            && text.matches("末尾1件").count() == 2
            && !text.contains("実績には含めません"),
        "{text}"
    );
}
