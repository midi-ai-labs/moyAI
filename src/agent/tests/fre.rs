use super::*;
use serde_json::json;

fn config(enabled: bool) -> ResolvedConfig {
    let mut c = ResolvedConfig::default();
    c.session.fre_enabled = enabled;
    c.permissions.access_mode = AccessMode::FullAccess;
    c
}
fn answer(s: impl Into<String>) -> ScriptedResponse {
    ScriptedResponse {
        events: vec![LlmEvent::TextDelta(s.into())],
        finish_reason: FinishReason::Stop,
    }
}
fn initial() -> ScriptedResponse {
    answer(json!({"kind":"change","checks":[{"title":"出力先","relation":"review","refs":[{"id":0,"quote":"hello.txt"}],"reason":"変更後に確認"}]}).to_string())
}
fn write(id: &str, content: &str) -> ScriptedResponse {
    review_fixture_call(id, "write", json!({"path":"hello.txt","content":content}))
}
fn read(id: &str) -> ScriptedResponse {
    review_fixture_call(id, "read", json!({"path":"hello.txt"}))
}
fn report(run: &ScriptedRun) -> String {
    run.events
        .iter()
        .find_map(|event| match event {
            RunEvent::RecoverableRuntimeFeedback { feedback, .. }
                if feedback.public_message.starts_with("FRE 検証結果") =>
            {
                Some(feedback.public_message.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "no report: {:?}, requests {}",
                run.summary,
                run.requests.len()
            )
        })
}

#[tokio::test]
async fn host_registers_before_work_and_saves_report_even_when_model_skips() {
    let run = run_scripted_with_control_tool_and_protocol_recording(
        config(true),
        vec![initial(), scripted_write_call("effect"), answer("検査済み")],
        RunControl::new(),
        Arc::new(ReviewEffectFixture),
    )
    .await
    .unwrap();
    let saved = run
        .store
        .protocol_event_store()
        .list_history_items_for_session(run.session_id)
        .unwrap();
    let reports = saved
        .iter()
        .filter_map(|i| match &i.payload {
            HistoryItemPayload::DurableFeedback { feedback }
                if feedback.public_message.starts_with("FRE") =>
            {
                Some(&feedback.public_message)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reports.len(), 2, "{:?}", run.summary);
    assert!(reports[0].contains("V1 出力先"), "{reports:?}");
    assert!(reports[1].contains("未検証") && reports[1].contains("Z3 0回"));
    assert_eq!(*reports[1], report(&run));
    let registration = run
        .events
        .iter()
        .position(|e| matches!(e, RunEvent::RecoverableRuntimeFeedback { .. }))
        .unwrap();
    let effect = run
        .events
        .iter()
        .position(|e| matches!(e, RunEvent::ToolCallCompleted { .. }))
        .unwrap();
    assert!(registration < effect);
    assert!(
        !run.events
            .iter()
            .any(|e| matches!(e,RunEvent::TextDelta{delta,..} if delta.contains("checks")))
    );
    assert_eq!(run.requests.len(), 3);
    assert!(run.requests[0].tools.is_empty());
    assert_eq!(run.summary.unwrap().status(), SessionStatus::Completed);
}

#[tokio::test]
async fn same_tools_and_permissions_with_and_without_fre() {
    let off = run_scripted(config(false), vec![answer("ok")])
        .await
        .unwrap();
    let on = run_scripted(config(true), vec![initial(), answer("ok")])
        .await
        .unwrap();
    assert_eq!(off.requests.len(), 1);
    assert_eq!(on.requests.len(), 2);
    let tools = |q: &ChatRequest| q.tools.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    assert_eq!(tools(&off.requests[0]), tools(&on.requests[1]));
    for name in ["read", "write", "shell"] {
        assert!(tools(&on.requests[1]).contains(&name.to_owned()));
    }
    assert!(
        !off.events
            .iter()
            .any(|e| matches!(e, RunEvent::RecoverableRuntimeFeedback { .. }))
    );
    assert!(report(&on).contains("保留1"));
}

#[tokio::test]
async fn rejected_plans_are_not_successes_or_calls_to_tools() {
    for (plan,reason) in [(answer("not json"),"形式が不正"),(scripted_write_call("forbidden"),"許可していない操作"),
        (answer(json!({"kind":"review","checks":[{"title":"不正","relation":"balance","refs":[{"id":0,"quote":"NEVER"}]}]}).to_string()),"引用が原文と一致しません")]{
        let run=run_scripted(config(true),vec![plan,answer("ok")]).await.unwrap();
        let result=report(&run);
        assert!(result.contains(reason) && result.contains("Z3 0回") && result.contains("確認が必要"),"{result}");
        assert!(!run.root.join("hello.txt").exists());
        assert!(!run.events.iter().any(|e|matches!(e,RunEvent::ToolCallCompleted{..})));
    }
}

#[tokio::test]
async fn one_bad_candidate_does_not_erase_or_certify_others() {
    let plan=answer(json!({"kind":"review","checks":[
        {"title":"malformed","relation":"bad","refs":[]},
        {"title":"priority","relation":"decision","refs":[{"id":0,"quote":"hello.txt"}],"reason":"未決"}
    ]}).to_string());
    let run = run_scripted(config(true), vec![plan, answer("ok")])
        .await
        .unwrap();
    let text = report(&run);
    assert!(
        text.contains("検証項目の形式が不正")
            && text.contains("V1 判断待ち")
            && text.contains("Z3 0回"),
        "{text}"
    );
}

#[tokio::test]
async fn literal_preservation_is_independent_of_the_solver() {
    for (out, expected) in [("hello.txt", "成立1"), ("bye", "不成立1")] {
        let plan=answer(json!({"kind":"preserve","checks":[{"title":"name","relation":"preserve","refs":[{"id":0,"quote":"hello.txt"}]}]}).to_string());
        let run = run_scripted(config(true), vec![plan, answer(out)])
            .await
            .unwrap();
        let r = report(&run);
        assert!(
            r.contains(expected) && r.contains("Z3 0回") && r.contains("Lean＋LHL 0回"),
            "{r}"
        );
    }
}

#[tokio::test]
async fn ambiguous_preservation_quotes_do_not_require_echoing_instructions() {
    let plan = answer(
        json!({"kind":"preserve","checks":[{"title":"name","relation":"preserve",
            "refs":[{"id":0,"quote":"hello.txt"},{"id":0,"quote":"write"}]}]})
        .to_string(),
    );
    let run = run_scripted(config(true), vec![plan, answer("hello.txt")])
        .await
        .unwrap();
    let r = report(&run);
    assert!(
        r.contains("V1 未検証") && r.contains("維持する表記を特定できません"),
        "{r}"
    );
    assert!(!r.contains("表記を照合しました"), "{r}");
}

fn limits(limit: i64) -> ScriptedResponse {
    answer(json!({"kind":"change","checks":[{"title":"上限","relation":"equivalent","refs":[{"id":1,"quote":format!("上限{limit}台")}],
        "model":{"check":"compare","variables":["n"],"assumptions":[{"op":"ge","args":["n",0]}],
            "left":{"op":"le","args":["n",5]},"right":{"op":"le","args":["n",limit]}}}]}).to_string())
}

#[tokio::test]
async fn read_is_a_separate_check_and_only_counts_if_the_file_is_still_current() {
    for modify in [true, false] {
        let plan=answer(json!({"kind":"review","checks":[{"title":"全文取得","relation":"read","refs":[{"id":0,"quote":"hello.txt"}]}]}).to_string());
        let mut responses = vec![plan, write("a", "上限5台"), read("b"), limits(5)];
        if modify {
            responses.push(write("c", "changed"));
        }
        responses.push(answer("ok"));
        let run = run_scripted(config(true), responses).await.unwrap();
        let r = report(&run);
        if modify {
            assert!(r.contains("V1 未検証") && r.contains("V2 失効"), "{r}");
        } else {
            assert!(r.contains("V1 成立") && r.contains("全行取得"), "{r}");
        }
    }
}

#[tokio::test]
async fn real_read_invalidates_old_claims_and_finds_unquoted_rules() {
    let run = run_scripted(
        config(true),
        vec![
            initial(),
            write("a", "上限5台、例外2台\n単価を確認"),
            read("b"),
            limits(5),
            write("c", "上限3台、例外2台\n単価を確認"),
            read("d"),
            limits(3),
            answer("ok"),
        ],
    )
    .await
    .unwrap();
    let r = report(&run);
    assert!(
        r.contains("V2 失効")
            && r.contains("V3")
            && r.contains("漏れ候補")
            && r.contains("行番号 1, 2"),
        "{r}"
    );
    assert!(!r.contains("変更後に再読できていない"), "{r}");
    assert_eq!(run.requests.len(), 8);
}

#[tokio::test]
#[ignore = "local offline verification assets"]
async fn true_reverse_implication_does_not_hide_a_counterexample_in_the_other_direction() {
    let plan = answer(
        json!({"kind":"review","checks":[{"title":"two limits",
        "refs":[{"id":0,"quote":"hello.txt"}],"relation":"right_implies_left",
        "model":{"check":"compare","variables":["n"],
            "left":{"op":"le","args":["n",7]},"right":{"op":"le","args":["n",4]}}}]})
        .to_string(),
    );
    let run = run_scripted(config(true), vec![plan, answer("ok")])
        .await
        .unwrap();
    let r = report(&run);
    println!("{r}");
    assert!(
        r.lines().next().unwrap().contains("左右の条件に差")
            && r.contains("成立1、不成立0")
            && r.contains("左→右 不成立、右→左 成立、同値 不成立")
            && r.contains("左のみ"),
        "{r}"
    );
}

#[tokio::test]
#[ignore = "local offline verification assets"]
async fn actual_verifiers_and_reread_in_the_normal_agent_loop() {
    let proof = answer(
        json!({"kind":"change","checks":[{"title":"合計","refs":[{"id":0,"quote":"hello.txt"}],
        "relation":"balance","model":{"check":"balance","left_delta":-7,"right_delta":7}}]})
        .to_string(),
    );
    let run = run_scripted(
        config(true),
        vec![
            proof,
            write("a", "上限5台"),
            read("b"),
            limits(5),
            write("c", "上限3台"),
            read("d"),
            limits(3),
            answer("ok"),
        ],
    )
    .await
    .unwrap();
    let r = report(&run);
    println!("{r}");
    assert!(
        r.contains("V1 成立")
            && r.contains("Lean＋LHL 1回")
            && r.contains("V2 失効")
            && r.contains("V3 不成立")
            && r.contains("左のみ"),
        "{r}"
    );
}
