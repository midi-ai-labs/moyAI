use super::*;
use crate::protocol::{ModelResponseId, TurnId};
use crate::storage::{SqliteStore, StoragePaths};

struct Fixture {
    _tmp: tempfile::TempDir,
    memory: Memory,
    p: ProjectId,
}
pub(crate) fn approved_text_fixture(store: &StoreBundle, p: ProjectId, session: SessionId) -> Ulid {
    let m = Memory::new(store);
    m.set_enabled(None, true).unwrap();
    let source = m
        .change(|db| {
            Ok(dialogue(db, session, 0, i64::MAX)?
                .into_iter()
                .find(|l| l.source.author == Author::User)
                .unwrap()
                .source)
        })
        .unwrap();
    let id = Ulid::new();
    let memo = Memo {
        id,
        revision: Ulid::new(),
        title: "historical approval".into(),
        detail: "MEMORY_ONLY_APPROVED: 承認済み".into(),
        kind: Kind::Decision,
        scope: "project".into(),
        edited: true,
        sources: vec![source],
    };
    publish(&m.dir(p), &Notes::new(), &BTreeMap::from([(id, memo)])).unwrap();
    id
}
fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let data = camino::Utf8PathBuf::from_path_buf(tmp.path().join("data")).unwrap();
    let store = SqliteStore::open(&StoragePaths {
        database_path: data.join("moyai.sqlite3"),
        truncation_dir: data.join("truncation"),
        data_dir: data,
    })
    .unwrap();
    store.migrate().unwrap();
    let memory = Memory::new(&StoreBundle::new(store));
    let p = project(&memory);
    assert!(memory.generation().unwrap().is_none());
    memory.set_enabled(None, true).unwrap();
    Fixture {
        _tmp: tmp,
        memory,
        p,
    }
}
#[cfg(feature = "tauri-desktop")]
#[test]
fn memory_starts_on_and_an_explicit_off_survives_the_next_start() {
    let tmp = tempfile::tempdir().unwrap();
    let data = camino::Utf8PathBuf::from_path_buf(tmp.path().join("data")).unwrap();
    let store = SqliteStore::open(&StoragePaths {
        database_path: data.join("moyai.sqlite3"),
        truncation_dir: data.join("truncation"),
        data_dir: data,
    })
    .unwrap();
    store.migrate().unwrap();
    let memory = Memory::new(&StoreBundle::new(store));
    memory.enable_on_first_use().unwrap();
    let first = memory.generation().unwrap();
    assert!(first.is_some());
    memory.enable_on_first_use().unwrap();
    assert_eq!(memory.generation().unwrap(), first);
    memory.set_enabled(first, false).unwrap();
    memory.enable_on_first_use().unwrap();
    assert!(memory.generation().unwrap().is_none());
}
fn project(memory: &Memory) -> ProjectId {
    let p = ProjectId::new();
    memory.change(|db|{
        db.execute("INSERT INTO projects(id,root_path,display_name,vcs_kind,created_at_ms,updated_at_ms) VALUES (?1,?2,'test','none',1,1)",params![p.to_string(),format!("C:/test/{p}")])?;
        Ok(())
    }).unwrap();
    p
}
fn session(memory: &Memory, p: ProjectId) -> SessionId {
    let session = SessionId::new();
    memory.change(|db|{
        db.execute("INSERT INTO sessions(id,project_id,title,status,cwd_path,model_name,base_url,created_at_ms,updated_at_ms,completed_at_ms)
        VALUES (?1,?2,'Example','completed',?3,'test','http://localhost',1,1,1)",
        params![session.to_string(),p.to_string(),format!("C:/test/{p}")])?;
        Ok(())
    }).unwrap();
    session
}
fn say(m: &Memory, s: SessionId, user: &str, answer: &str) -> HistoryItemId {
    let first = HistoryItemId::new();
    let turn = TurnId::new();
    m.change(|db|{
        db.execute("INSERT INTO protocol_turn_sequence_allocators(session_id,turn_id,next_sequence_no) VALUES (?1,?2,3)",
            params![s.to_string(),turn.to_string()])?;
        for (seq,id,payload) in [
            (1,first,Item::UserTurn{content:vec![ContentPart::Text{text:user.into()}],prompt_dispatch:None,editor_context:None}),
            (2,HistoryItemId::new(),Item::AssistantMessage{response_id:ModelResponseId::new(),content:vec![ContentPart::Text{text:answer.into()}]})
        ]{
            db.execute("INSERT INTO protocol_history_items(id,session_id,scope_kind,turn_id,sequence_no,payload_json,payload_sha256,created_at_ms)
                VALUES (?1,?2,'turn',?3,?4,?5,'digest',1)",params![id.to_string(),s.to_string(),turn.to_string(),seq,serde_json::to_string(&payload)?])?;
            db.execute("INSERT INTO protocol_item_append_order(session_id,scope_kind,turn_id,sequence_no,source_kind,source_id)
                VALUES (?1,'turn',?2,?3,'history_item',?4)",params![s.to_string(),turn.to_string(),seq,id.to_string()])?;
        }
        Ok(())
    }).unwrap();
    first
}
fn next(m: &Memory, p: ProjectId, user: &str) -> (Turn, i64) {
    let s = session(m, p);
    let first = say(m, s, user, "Here is a proposed option.");
    let t = m.begin(p, s, Some(first)).unwrap().unwrap();
    let last = m.finished(&t, 1000).unwrap().unwrap();
    (t, last)
}
fn proposal(batch: &Batch, detail: &str) -> serde_json::Value {
    let line = batch
        .inputs
        .iter()
        .find(|l| l.source.author == Author::User)
        .unwrap();
    serde_json::json!({"action":"add","kind":"decision","scope":"project","title":"Output convention","detail":detail,"source":line.source.number,"quote":line.text})
}
fn submit(m: &Memory, b: &Batch, p: serde_json::Value) -> bool {
    m.finish(b, &serde_json::json!({"changes":[p]}).to_string())
        .unwrap()
}
fn seed(m: &Memory, p: ProjectId) -> (Turn, Memo) {
    let (t, last) = next(m, p, "Use green from now on.");
    let b = m.prepare(&t, last).unwrap().unwrap();
    assert!(submit(m, &b, proposal(&b, "green")));
    assert!(m.prepare(&t, last).unwrap().is_none());
    assert!(m.finished(&t, 1200).unwrap().is_none());
    let note = m.view(Some(p)).unwrap().notes.remove(0);
    (t, note)
}

#[test]
fn late_older_answer_cannot_reverse_a_correction_and_index_stays_frozen() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (first, n1) = next(&m, p, "Please use blue for all future reports.");
    let (second, n2) = next(&m, p, "Correction: use orange going forward.");
    assert!(second.index.contains("Example") && second.index.contains(&format!("#{n1}")));
    let newer = m.prepare(&second, n2).unwrap().unwrap();
    let mut correct = proposal(&newer, "orange");
    correct["kind"] = "correction".into();
    assert!(submit(&m, &newer, correct));
    let older = m.prepare(&first, n1).unwrap().unwrap();
    assert!(submit(&m, &older, proposal(&older, "blue")));
    let note = m.view(Some(p)).unwrap().notes.remove(0);
    assert_eq!(note.detail, "orange");
    assert_eq!(note.sources[0].session, second.session);
    assert!(
        m.begin(p, first.session, None)
            .unwrap()
            .unwrap()
            .index
            .is_empty()
    );
    let (new, ..) = next(&m, p, "Use the project standard.");
    assert!(new.index.contains(&note.id.to_string()));
    assert!(!new.index.contains("orange"));
    assert_eq!(
        m.read(&new, note.id).unwrap(),
        serde_json::to_value(&note).unwrap()
    );
}

#[test]
fn paired_context_is_not_user_authority_and_only_new_input_is_reconsidered() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (t, last) = next(&m, p, "Review the proposal.");
    let b = m.prepare(&t, last).unwrap().unwrap();
    assert!(m.finish(&b, "bad json").is_err());
    assert!(m.finish(&b, r#"{"changes":[]}"#).unwrap());
    say(&m, t.session, "それで", "Carry out the proposal.");
    let second = m.finished(&t, 2000).unwrap().unwrap();
    let b = m.prepare(&t, second).unwrap().unwrap();
    let input = b.prompt();
    assert!(
        input.contains("Here is a proposed option.")
            && input.contains("それで")
            && !input.contains("Review the proposal.")
    );
    let prev = &b.inputs[0];
    let mut offered = proposal(&b, "invented");
    offered["source"] = prev.source.number.into();
    offered["quote"] = prev.text.clone().into();
    assert!(submit(&m, &b, offered));
    assert!(m.view(Some(p)).unwrap().notes.is_empty());
    // An ambiguous reply is evaluated with its alternatives, not as a banned word.
    let s = session(&m, p);
    let first = say(
        &m,
        s,
        "Please suggest formats.",
        "Choose one: a list or a table?",
    );
    let t = m.begin(p, s, Some(first)).unwrap().unwrap();
    say(&m, s, "それで", "I need a choice.");
    let l = m.finished(&t, 3000).unwrap().unwrap();
    let b = m.prepare(&t, l).unwrap().unwrap();
    let prompt: serde_json::Value = serde_json::from_str(&b.prompt()).unwrap();
    assert_eq!(
        prompt["pairs"][1]["previous_answer"]["text"],
        "Choose one: a list or a table?"
    );
    assert_eq!(prompt["pairs"][1]["user"]["text"], "それで");
    assert!(m.finish(&b, r#"{"changes":[]}"#).unwrap());
    assert!(m.view(Some(p)).unwrap().notes.is_empty());
    let (t, l) = next(&m, p, "Use this format once.");
    let b = m.prepare(&t, l).unwrap().unwrap();
    let mut once = proposal(&b, "one-off");
    once["scope"] = "once".into();
    assert!(submit(&m, &b, once));
    let (t, l) = next(&m, p, "A new request.");
    let b = m.prepare(&t, l).unwrap().unwrap();
    let mut wrong = proposal(&b, "not grounded");
    wrong["source"] = (-5).into();
    assert!(
        b.apply(&serde_json::json!({"changes":[wrong]}).to_string())
            .is_err()
    );
    assert!(m.view(Some(p)).unwrap().notes.is_empty());
}

#[test]
fn manual_edits_deletion_and_off_win_even_while_provider_is_running() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (_, note) = seed(&m, p);
    let (t, last) = next(&m, p, "Use yellow going forward.");
    let b = m.prepare(&t, last).unwrap().unwrap();
    let replacement = |batch: &Batch| {
        let mut change = proposal(batch, "yellow");
        change["action"] = "replace".into();
        change["id"] = serde_json::to_value(note.id).unwrap();
        change
    };
    m.revise(
        p,
        note.id,
        note.revision,
        Some((note.title.clone(), "human".into())),
    )
    .unwrap();
    assert!(!submit(&m, &b, replacement(&b)));
    assert!(m.revise(p, note.id, note.revision, None).is_err());
    let (t, last) = next(&m, p, "Use yellow on future days.");
    let retry = m.prepare(&t, last).unwrap().unwrap();
    assert!(submit(&m, &retry, replacement(&retry)));
    let current = m.view(Some(p)).unwrap().notes.remove(0);
    assert_eq!(current.detail, "human");
    let (x, n) = next(&m, p, "New request.");
    let batch = m.prepare(&x, n).unwrap().unwrap();
    m.revise(p, current.id, current.revision, None).unwrap();
    assert!(!submit(&m, &batch, replacement(&batch)));
    assert!(m.read(&x, current.id).is_err());
    assert!(m.view(Some(p)).unwrap().notes.is_empty());
    assert!(m.prepare(&x, n).unwrap().is_none());
    let (x, n) = next(&m, p, "Please use purple.");
    let before = m.prepare(&x, n).unwrap().unwrap();
    m.set_enabled(m.generation().unwrap(), false).unwrap();
    assert!(!submit(&m, &before, proposal(&before, "stale")));
    assert!(m.begin(p, x.session, None).unwrap().is_none());
    assert!(m.prepare(&x, n).unwrap().is_none());
    m.set_enabled(None, true).unwrap();
    assert!(!m.current(&x).unwrap());
    assert!(m.view(Some(p)).unwrap().notes.is_empty());
}

#[tokio::test]
async fn another_project_is_isolated_and_session_deletion_removes_only_its_evidence() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (first, note) = seed(&m, p);
    let q = project(&m);
    let (foreign, _) = next(&m, q, "unrelated");
    assert!(foreign.index.is_empty());
    assert!(m.read(&foreign, note.id).is_err());
    assert!(m.begin(q, first.session, None).unwrap().is_none());
    assert!(m.revise(q, note.id, note.revision, None).is_err());
    let (t, l) = next(&m, p, "Use green for all reports.");
    let b = m.prepare(&t, l).unwrap().unwrap();
    assert!(submit(&m, &b, proposal(&b, "green")));
    assert_eq!(m.view(Some(p)).unwrap().notes[0].sources.len(), 2);
    m.store
        .session_repo()
        .delete_session_tree(first.session)
        .await
        .unwrap();
    assert_eq!(
        m.view(Some(p)).unwrap().notes[0].sources[0].session,
        t.session
    );
    m.store
        .session_repo()
        .delete_session_tree(t.session)
        .await
        .unwrap();
    assert!(m.view(Some(p)).unwrap().notes.is_empty());
    assert!(!m.dir(p).join(format!("{}.md", note.id)).exists());
    assert_eq!(fs::read_to_string(m.dir(p).join(INDEX)).unwrap(), "");
}

#[test]
fn new_input_invalidates_prepared_result_and_large_indexes_are_bounded() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (t, l) = next(&m, p, "Please use X in future.");
    let b = m.prepare(&t, l).unwrap().unwrap();
    say(&m, t.session, "Correct that decision.", "Updated");
    assert!(!submit(&m, &b, proposal(&b, "stale")));
    let mut notes = Notes::new();
    for n in 0..200 {
        let id = Ulid::new();
        notes.insert(
            id,
            Memo {
                id,
                revision: id,
                title: format!("決定 {n} {}", "長".repeat(60)),
                detail: "private details".into(),
                kind: Kind::Decision,
                scope: "project".into(),
                edited: false,
                sources: vec![b.inputs[0].source.clone()],
            },
        );
    }
    let public = index(&notes, "Pending: test");
    assert!(public.len() <= INDEX_BYTES && public.ends_with("Pending: test"));
    assert!(!public.contains("private details"));
}

// A frozen index is also the authority to read a memory in a continuing chat.
#[test]
fn edit_and_delete_do_not_hide_other_entries_or_import_later_notes() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (_, one) = seed(&m, p);
    let (source, last) = next(&m, p, "Remember the second reference.");
    let batch = m.prepare(&source, last).unwrap().unwrap();
    let mut item = proposal(&batch, "retained");
    item["title"] = "Independent reference".into();
    assert!(submit(&m, &batch, item));
    let other = m
        .view(Some(p))
        .unwrap()
        .notes
        .into_iter()
        .find(|n| n.id != one.id)
        .unwrap();
    let (chat, _) = next(&m, p, "Continue.");
    let (future, n) = next(&m, p, "Remember a later reference.");
    let b = m.prepare(&future, n).unwrap().unwrap();
    let mut later = proposal(&b, "future only");
    later["title"] = "Unrelated later reference".into();
    assert!(submit(&m, &b, later));
    m.revise(
        p,
        one.id,
        one.revision,
        Some(("Updated heading".into(), "personal edit".into())),
    )
    .unwrap();
    let view = m.begin(p, chat.session, None).unwrap().unwrap();
    assert!(view.index.contains("Independent reference"));
    assert!(!view.index.contains("Unrelated later reference"));
    assert!(!view.index.contains("Output convention"));
    assert_eq!(
        m.read(&view, other.id).unwrap(),
        serde_json::to_value(&other).unwrap()
    );
    let edited = m
        .view(Some(p))
        .unwrap()
        .notes
        .into_iter()
        .find(|n| n.id == one.id)
        .unwrap();
    m.revise(p, one.id, edited.revision, None).unwrap();
    let revised = m.begin(p, chat.session, None).unwrap().unwrap();
    assert_eq!(
        m.read(&revised, other.id).unwrap(),
        serde_json::to_value(&other).unwrap()
    );
    assert!(m.read(&revised, one.id).is_err());
}

#[test]
fn agreement_to_one_explicit_question_is_grounded_in_the_users_reply() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let s = session(&m, p);
    let first = say(
        &m,
        s,
        "Choose a default heading.",
        "Should future notices always start with North?",
    );
    let t = m.begin(p, s, Some(first)).unwrap().unwrap();
    let l = m.finished(&t, 100).unwrap().unwrap();
    let b = m.prepare(&t, l).unwrap().unwrap();
    m.finish(&b, r#"{"changes":[]}"#).unwrap();
    say(&m, s, "お願いします", "Confirmed.");
    let last = m.finished(&t, 200).unwrap().unwrap();
    let b = m.prepare(&t, last).unwrap().unwrap();
    let prompt: serde_json::Value = serde_json::from_str(&b.prompt()).unwrap();
    assert_eq!(
        prompt["pairs"][0]["previous_answer"]["text"],
        "Should future notices always start with North?"
    );
    let mut item = proposal(&b, "Use North for future notices.");
    item["title"] = "Default heading".into();
    assert!(submit(&m, &b, item));
    let notes = m.view(Some(p)).unwrap().notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0].sources[0].number,
        prompt["pairs"][0]["user"]["number"].as_i64().unwrap()
    );
    assert_eq!(notes[0].sources[0].author, Author::User);
}

#[test]
fn ordinary_policy_words_survive_but_credential_values_do_not() {
    let Fixture { memory: m, p, _tmp } = fixture();
    for line in [
        "task-12",
        "risk-based",
        "APIキーは環境変数から読む方針にします",
        "パスワードの保管方法を見直す",
        "Use a password manager for future work.",
    ] {
        let (t, l) = next(&m, p, line);
        let b = m.prepare(&t, l).unwrap().unwrap();
        assert!(
            b.prompt().contains(line),
            "excluded ordinary wording: {line}"
        );
    }
    for line in [
        "sk-12345678901234567890",
        "api_key = 'redacted-test-value'",
        "Bearer sample-token-12345678",
        "パスワード：abc1234",
        "-----BEGIN PRIVATE KEY-----",
        "APIキーはsk-test-0000000000000000です",
    ] {
        assert!(sensitive(line), "credential retained");
    }
}

#[test]
fn invalid_output_and_empty_changes_have_distinct_private_results() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (t, l) = next(&m, p, "private phrase for testing");
    let b = m.prepare(&t, l).unwrap().unwrap();
    assert!(m.finish(&b, "private phrase for testing").is_err());
    let report = || serde_json::to_value(m.view(Some(p)).unwrap()).unwrap()["last"].clone();
    let failed = report();
    assert!(failed["at_ms"].as_i64().unwrap_or(0) > 0);
    assert_eq!(failed["outcome"]["kind"], "failed");
    assert!(!failed.to_string().contains("private phrase"));
    assert!(m.finish(&b, r#"{"changes":[]}"#).unwrap());
    assert_eq!(report()["outcome"]["kind"], "empty");
    assert!(report()["outcome"]["reason"].is_null());
}

// Only eligible history can be consulted while the organizer is idle.

#[test]
fn pending_chat_is_readable_after_restart_only_inside_its_indexed_scope() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let s = session(&m, p);
    say(&m, s, "before opt in", "not eligible");
    let f = say(
        &m,
        s,
        "Use green in all reports.",
        "a proposal that should not transfer",
    );
    let t = m.begin(p, s, Some(f)).unwrap().unwrap();
    say(
        &m,
        s,
        "Correction: use blue from now on.",
        "Blue confirmed.",
    );
    let end = m.finished(&t, 200).unwrap().unwrap();
    let paths = m.store.paths().clone();
    drop(m);
    let db = SqliteStore::open(&paths).unwrap();
    db.migrate().unwrap();
    let reopened = Memory::new(&StoreBundle::new(db));
    let backlog = reopened.pending().unwrap();
    assert_eq!(backlog.len(), 1);
    assert_eq!(backlog[0].0.session, s);
    assert_eq!(backlog[0].1, end);
    let (chat, _) = next(&reopened, p, "Continue.");
    let source: Ulid = s.to_string().parse().unwrap();
    assert!(chat.index.contains(&s.to_string()));
    let read = serde_json::to_string(&reopened.read(&chat, source).unwrap()).unwrap();
    assert!(
        read.contains("Use green")
            && read.contains("Correction: use blue")
            && read.contains("Blue confirmed.")
    );
    assert!(
        !read.contains("before opt in")
            && !read.contains("not eligible")
            && !read.contains("a proposal")
    );
    let (foreign, _) = next(&reopened, project(&reopened), "Other.");
    assert!(reopened.read(&foreign, source).is_err());
    let b = reopened.prepare(&t, end).unwrap().unwrap();
    reopened.finish(&b, r#"{"changes":[]}"#).unwrap();
    assert!(reopened.read(&chat, source).is_err());
    reopened
        .set_enabled(reopened.generation().unwrap(), false)
        .unwrap();
    assert!(reopened.read(&chat, source).is_err());
}

// Deletion must also invalidate a pending reference before any first memo exists.
#[tokio::test]
async fn deleting_an_unorganized_chat_removes_just_its_reference() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (a, _) = next(&m, p, "First.");
    let (b, _) = next(&m, p, "Second.");
    let (c, _) = next(&m, p, "Third.");
    m.store
        .session_repo()
        .delete_session_tree(a.session)
        .await
        .unwrap();
    let changed = m.begin(p, c.session, None).unwrap().unwrap();
    assert!(!changed.index.contains(&a.session.to_string()));
    assert!(changed.index.contains(&b.session.to_string()));
    assert!(
        m.read(&changed, b.session.to_string().parse().unwrap())
            .is_ok()
    );
    assert!(m.read(&c, a.session.to_string().parse().unwrap()).is_err());
    assert!(
        !m.pending()
            .unwrap()
            .iter()
            .any(|(turn, _)| turn.session == a.session)
    );
}

#[test]
fn organization_result_is_project_local_and_failure_keeps_the_range_pending() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (turn, last) = next(&m, p, "Private text");
    m.record(
        &turn,
        Outcome::Failed {
            reason: Failure::Network,
        },
    );
    let stored = m.view(Some(p)).unwrap().last.unwrap();
    assert_eq!(
        stored.outcome,
        Outcome::Failed {
            reason: Failure::Network
        }
    );
    assert!(
        !fs::read_to_string(m.dir(p).join(LAST_RESULT))
            .unwrap()
            .contains("Private")
    );
    assert!(m.view(Some(project(&m))).unwrap().last.is_none());
    let b = m.prepare(&turn, last).unwrap().unwrap();
    assert!(submit(&m, &b, proposal(&b, "default")));
    assert!(m.pending().unwrap().is_empty());
    assert_eq!(
        m.view(Some(p)).unwrap().last.unwrap().outcome,
        Outcome::Saved { count: 1 }
    );
    m.set_enabled(m.generation().unwrap(), false).unwrap();
    assert!(m.view(Some(p)).unwrap().last.is_none());
}

// Follow a pending conversation through its first completed organization.
#[test]
fn pending_reference_becomes_a_readable_note_when_the_chat_continues() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (source, last) = next(&m, p, "Use blue going forward.");
    let (chat, _) = next(&m, p, "Start another task.");
    let pending = source.session.to_string().parse().unwrap();
    assert!(m.read(&chat, pending).is_ok());
    let batch = m.prepare(&source, last).unwrap().unwrap();
    assert!(submit(&m, &batch, proposal(&batch, "blue")));
    let memo = m.view(Some(p)).unwrap().notes.remove(0);
    let resumed = m.begin(p, chat.session, None).unwrap().unwrap();
    assert_eq!(m.read(&resumed, memo.id).unwrap()["detail"], "blue");
    assert!(!resumed.index.contains(&source.session.to_string()));
    assert!(m.read(&resumed, pending).is_err());
    m.revise(p, memo.id, memo.revision, None).unwrap();
    let deleted = m.begin(p, chat.session, None).unwrap().unwrap();
    assert!(deleted.index.is_empty());
    assert!(m.read(&chat, pending).is_err());
    assert!(m.read(&deleted, memo.id).is_err());
}

#[test]
fn pending_replacement_keeps_unrelated_lines_and_no_duplicate_or_future_notes() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (_, existing) = seed(&m, p);
    let (source, last) = next(&m, p, "Use blue and a new heading.");
    let (other, empty_last) = next(&m, p, "No lasting changes.");
    let (chat, _) = next(&m, p, "Continue.");
    let (later, n) = next(&m, p, "A separate topic.");
    let later_batch = m.prepare(&later, n).unwrap().unwrap();
    let mut unrelated = proposal(&later_batch, "later only");
    unrelated["title"] = "Future topic".into();
    assert!(submit(&m, &later_batch, unrelated));
    let b = m.prepare(&source, last).unwrap().unwrap();
    let mut edit = proposal(&b, "blue");
    edit["action"] = "replace".into();
    edit["id"] = existing.id.to_string().into();
    edit["title"] = "Updated convention".into();
    let mut added = proposal(&b, "new heading");
    added["title"] = "New heading".into();
    assert!(
        m.finish(&b, &serde_json::json!({"changes":[edit,added]}).to_string())
            .unwrap()
    );
    let resumed = m.begin(p, chat.session, None).unwrap().unwrap();
    assert_eq!(resumed.index.matches(&existing.id.to_string()).count(), 1);
    assert!(resumed.index.contains("Updated convention"));
    assert!(resumed.index.contains("New heading"));
    assert!(!resumed.index.contains("Future topic"));
    assert!(!resumed.index.contains(&source.session.to_string()));
    assert_eq!(m.read(&resumed, existing.id).unwrap()["detail"], "blue");
    let other_line = chat
        .index
        .lines()
        .find(|l| l.contains(&other.session.to_string()))
        .unwrap();
    assert!(resumed.index.lines().any(|l| l == other_line));
    let empty = m.prepare(&other, empty_last).unwrap().unwrap();
    assert!(m.finish(&empty, r#"{"changes":[]}"#).unwrap());
    assert_eq!(
        m.begin(p, chat.session, None).unwrap().unwrap().index,
        resumed.index.replace(&format!("{other_line}\n"), "")
    );
}

#[test]
fn pending_reference_does_not_reveal_later_messages_in_the_same_source_chat() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let (source, _) = next(&m, p, "Use green.");
    let (chat, _) = next(&m, p, "Continue.");
    say(&m, source.session, "A later decision.", "Noted.");
    let last = m.finished(&source, 2000).unwrap().unwrap();
    let b = m.prepare(&source, last).unwrap().unwrap();
    let early = proposal(&b, "green");
    let mut late = proposal(&b, "later");
    let line = b
        .inputs
        .iter()
        .find(|l| l.text == "A later decision.")
        .unwrap();
    late["source"] = line.source.number.into();
    late["quote"] = line.text.clone().into();
    late["title"] = "Later decision".into();
    assert!(
        m.finish(&b, &serde_json::json!({"changes":[early,late]}).to_string())
            .unwrap()
    );
    let resumed = m.begin(p, chat.session, None).unwrap().unwrap();
    assert!(resumed.index.contains("Output convention"));
    assert!(!resumed.index.contains("Later decision"));
    assert!(!resumed.index.contains(&source.session.to_string()));
}

#[test]
fn recent_dialogue_keeps_the_newest_exchanges_and_needs_a_finished_answer() {
    let Fixture { memory: m, p, _tmp } = fixture();
    let s = session(&m, p);
    assert!(recent_dialogue(&m.store, s, 3).unwrap().is_empty());
    say(&m, s, "one", "first");
    say(&m, s, "two", "second");
    let texts = |lines| {
        recent_dialogue(&m.store, s, lines)
            .unwrap()
            .into_iter()
            .map(|(user, text)| format!("{user}:{text}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(3), ["false:first", "true:two", "false:second"]);
    assert_eq!(texts(9).len(), 4);
    say(&m, s, "three", "");
    assert!(texts(3).is_empty());
}
