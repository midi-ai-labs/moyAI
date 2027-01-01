import assert from "node:assert/strict";
import { manualCompletionTargets } from "../fixtures/manual_completion.mjs";
import test from "node:test";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";

import {
  createManualCase1Scenario, manualCase1PublicHistory, manualCase1FixtureConfig,
  manualCase1Prompt, manualCase1TerminalDecision, manualCase1UnittestResult,
  normalizeManualCase1Options,
} from "../scenarios/manual_case1.mjs";
import * as case1 from "../scenarios/manual_case1.mjs";
import { manualLiveConfigurationFailures, manualModesMatch, prepareManualModes } from "../drivers/manual_live_session.mjs";

const SPEC = fileURLToPath(new URL("../../manual_ST/case1/spec.md", import.meta.url));
const RAW = { provider_base_url: "http://provider.invalid:1234/v1", model: "exact-model", python_executable: process.execPath };
const ID = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const TURN = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
const TEST_OUTPUT = "......\n----------------------------------------------------------------------\nRan 6 tests in 0.001s\n\nOK\n";

function terminal(overrides = {}) {
  const projection = {
    confirmation_visible: false, busy: false, post_run_refresh_pending: false,
    background_mutation_pending: false, async_polling_required: false, pending_async_operations: [],
    run_status_key: "completed", task_activity_state: "idle", composer_submit_mode: "new_request", can_submit: true,
    ...manualCompletionTargets(ID, TURN),
    session_usage_label: "このチャットの累計: 276k tokens", session_usage_title: "完了した依頼の累計", session_usage_state: "complete",
    ...overrides,
  };
  return { visible_fatal_count: 0, visible_recoverable_error_count: 0, projection,
    composer: { count: 1, visible: true, run_target: structuredClone(projection.run_target) },
    session_usage: { count: 1, visible: true, text: projection.session_usage_label,
      title: projection.session_usage_title, state: projection.session_usage_state } };
}

test("Case1 reads the sole canonical prompt from the current spec without extra instructions", async () => {
  const spec = await readFile(SPEC, "utf8");
  const prompt = manualCase1Prompt(spec);
  assert.equal(prompt, "current directory に Python の CLI 電卓を作成してください。\n四則演算 (+, -, *, /) に対応し、`calculator.py` と `test_calculator.py` を current directory 直下へ作成してください。\n作業は current directory 以下のみで行い、最後に `python -m unittest` を実行して成功を確認してから終了してください。\nPython のテキスト入出力は UTF-8 前提で扱ってください。");
  assert.equal(manualCase1Prompt(spec.replaceAll("\r\n", "\n").replaceAll("\n", "\r\n")), prompt);
  assert.throws(() => manualCase1Prompt("## Canonical user request\nno fenced prompt"));
});

test("Case1 options require explicit endpoint/model/Python identity and carry only the secret environment name", () => {
  const options = normalizeManualCase1Options({ ...RAW, api_key_env: "CASE1_PROVIDER_KEY" });
  assert.equal(options.apiKeyEnv, "CASE1_PROVIDER_KEY");
  assert.equal(options.providerBaseUrl, RAW.provider_base_url);
  assert.equal(options.model, RAW.model);
  assert.equal(normalizeManualCase1Options(RAW).apiKeyEnv, "");
  assert.equal(normalizeManualCase1Options(RAW).approvalMode, "stop");
  assert.equal(normalizeManualCase1Options({ ...RAW, approval_mode: "operator" }).approvalMode, "operator");
  for (const change of [{ model: "" }, { provider_base_url: "http://user:secret@provider.invalid/v1" },
    { provider_base_url: "http://provider.invalid/v1?key=secret" }, { api_key_env: "secret value" },
    { python_executable: "python" }, { temperature: 0.1 }, { approval_mode: "always-approve" }]) assert.throws(() => normalizeManualCase1Options({ ...RAW, ...change }));
});

test("Case1 uses the current profile and local context budget with auto-review and no generation overrides", () => {
  const config = manualCase1FixtureConfig(normalizeManualCase1Options(RAW));
  assert.match(config, /provider_profile = "openai_compatible"/);
  assert.doesNotMatch(config, /^api_key_env\s*=/m);
  assert.match(config, /context_window = 131072/);
  assert.match(config, /access_mode = "auto_review"/);
  assert.doesNotMatch(config, /temperature|top_p|top_k|max_tokens|thinking|reasoning|extra_body|request_timeout/);
  assert.doesNotMatch(config, /\[side_chat\]|\[approve\]/);
});

test("manual live selects a boolean verification mode and stops on display or owner drift", async () => {
  const off = normalizeManualCase1Options(RAW);
  assert.equal(off.accessMode, "auto_review");
  assert.equal(off.formalVerification, false);
  for (const invalid of ["true", 1, null]) assert.throws(() =>
    normalizeManualCase1Options({ ...RAW, formal_verification: invalid }), TypeError);
  const on = normalizeManualCase1Options({ ...RAW, formal_verification: true });
  const actual = { mode: false, checked: "false", access: "auto_review", label: "代理で承認", dialog: false,
    target: { workspacePath: "fixture", ownerGeneration: "1", sessionId: ID } };
  assert.equal(manualModesMatch(actual, off), true);
  assert.equal(manualModesMatch({ ...actual, mode: true, checked: "true" }, on), true);
  for (const change of [{ label: "フルアクセス" }, { access: "full_access" }, { checked: "true" }, { dialog: true }]) {
    assert.equal(manualModesMatch({ ...actual, ...change }, off), false);
  }
  const args = { driver: { evaluate: async () => structuredClone(actual) }, sink: { record: async () => {} } };
  await assert.rejects(prepareManualModes({ ...args, options: on }), { code: "manual-mode-mismatch" });
  const check = await prepareManualModes({ ...args, options: off });
  await check();
  for (const target of [null, { ...actual.target, ownerGeneration: 1 }, { ...actual.target, sessionId: "old" }]) {
    assert.equal(manualModesMatch({ ...actual, target }, off), false);
  }
  for (const patch of [{ workspacePath: "other" }, { sessionId: TURN }, { ownerGeneration: "2" }]) {
    const original = actual.target;
    actual.target = { ...original, ...patch };
    await assert.rejects(check(), { code: "manual-mode-changed" });
    actual.target = original;
  }
  actual.label = "フルアクセス";
  await assert.rejects(check(), { code: "manual-mode-changed" });
});

test("manual live accepts an explicit context capacity and verifies the effective fixture value", () => {
  const defaults = normalizeManualCase1Options(RAW);
  assert.equal(defaults.contextWindow, undefined);
  const options = normalizeManualCase1Options({ ...RAW, context_window: 1_000_000 });
  assert.equal(options.contextWindow, 1_000_000);
  const config = manualCase1FixtureConfig(options);
  assert.match(config, /\[model\][\s\S]*context_window = 1000000\n/);
  assert.doesNotMatch(config, /temperature|top_p|top_k|max_tokens|thinking|reasoning|extra_body|request_timeout/);
  const fields = [{ key: "permissions.access_mode", value: "auto_review" },
    { key: "model.base_url", value: RAW.provider_base_url }, { key: "model.model", value: RAW.model },
    { key: "model.provider_profile", value: "openai_compatible" }, { key: "model.api_key_env", value: "" },
    { key: "model.context_window", value: "1000000" }];
  assert.deepEqual(manualLiveConfigurationFailures({ config_fields: fields }, options), []);
  assert.deepEqual(manualLiveConfigurationFailures({ config_fields: fields.map(field =>
    field.key === "model.context_window" ? { ...field, value: "131072" } : field) }, options),
  [{ key: "model.context_window", expected: "1000000", actual: "131072" }]);
  assert.deepEqual(manualLiveConfigurationFailures({ config_fields: fields.filter(field =>
    field.key !== "model.context_window") }, defaults), []);
});

test("manual live context capacity is an optional positive u32 number", () => {
  for (const value of [null, "1000000", true, 0, -1, 1.5, NaN, Infinity, 4_294_967_296]) {
    assert.throws(() => normalizeManualCase1Options({ ...RAW, context_window: value }), /context_window/);
  }
  for (const value of [1, 4_294_967_295]) {
    assert.equal(normalizeManualCase1Options({ ...RAW, context_window: value }).contextWindow, value);
  }
});

test("manual live options bind independent Sub and Approve to explicit models and credential references", () => {
  const options = normalizeManualCase1Options({ ...RAW, api_key_env: "SHARED_TEST_KEY",
    side_model: "small-chat", side_api_key_env: "SHARED_TEST_KEY",
    approve_model: "small-review", approve_api_key_env: "SHARED_TEST_KEY", access_mode: "auto_review" });
  assert.equal(options.sideModel, "small-chat");
  assert.equal(options.approveModel, "small-review");
  assert.equal(options.sideApiKeyEnv, options.apiKeyEnv);
  assert.equal(options.approveApiKeyEnv, options.apiKeyEnv);
  const config = manualCase1FixtureConfig(options);
  for (const [role, model] of [["side_chat", "small-chat"], ["approve", "small-review"]]) {
    const section = config.split(`[${role}]\n`)[1].split(/^\[/m)[0];
    assert.match(section, /base_url = "http:\/\/provider.invalid:1234\/v1"/);
    assert.match(section, /provider_profile = "openai_compatible"/);
    assert.match(section, /api_key_env = "SHARED_TEST_KEY"/);
    assert.equal(JSON.parse(section.match(/^model = (.+)$/m)[1]), model);
  }
  assert.match(config, /access_mode = "auto_review"/);
  assert.doesNotMatch(config, /temperature|top_p|top_k|max_tokens|thinking|reasoning|extra_body|request_timeout/);
  const isolated = normalizeManualCase1Options({ ...RAW, api_key_env: "MAIN_ONLY_KEY", side_model: "small", approve_model: "small" });
  assert.equal(isolated.sideApiKeyEnv, "");
  assert.equal(isolated.approveApiKeyEnv, "");
  assert.match(manualCase1FixtureConfig(isolated).split("[approve]\n")[1], /api_key_env = ""/);
  for (const role of ["side", "approve"]) {
    for (const model of [null, "", " padded ", "bad\nmodel", "x".repeat(1025)]) assert.throws(() => normalizeManualCase1Options({ ...RAW, [`${role}_model`]: model }), TypeError);
    for (const key of [null, 7, "Bearer secret", "KEY\nOTHER", "1_INVALID"]) assert.throws(() => normalizeManualCase1Options({ ...RAW, [`${role}_api_key_env`]: key }), TypeError);
  }
  for (const access_mode of [null, "default", "auto", true, "full-access"]) assert.throws(() => normalizeManualCase1Options({ ...RAW, access_mode }), TypeError);
  for (const access_mode of ["auto_review", "full_access"]) assert.equal(normalizeManualCase1Options({ ...RAW, access_mode }).accessMode, access_mode);
});

test("manual live preflight compares all configured roles and access mode without requiring legacy unused roles", () => {
  const options = normalizeManualCase1Options({ ...RAW, api_key_env: "SHARED_TEST_KEY", side_model: "chat", side_api_key_env: "SHARED_TEST_KEY",
    approve_model: "review", approve_api_key_env: "SHARED_TEST_KEY", access_mode: "auto_review" });
  const fields = [{ key: "permissions.access_mode", value: "auto_review" }];
  for (const [role, model] of [["model", "exact-model"], ["side_chat", "chat"], ["approve", "review"]]) {
    fields.push({ key: `${role}.base_url`, value: RAW.provider_base_url }, { key: `${role}.model`, value: model },
      { key: `${role}.provider_profile`, value: "openai_compatible" }, { key: `${role}.api_key_env`, value: "SHARED_TEST_KEY" });
  }
  assert.deepEqual(manualLiveConfigurationFailures({ config_fields: fields }, options), []);
  for (const key of ["approve.model", "approve.api_key_env", "side_chat.model", "side_chat.api_key_env", "permissions.access_mode"]) {
    const drifted = fields.map(field => field.key === key ? { ...field, value: "drift" } : field);
    assert.deepEqual(manualLiveConfigurationFailures({ config_fields: drifted }, options), [{ key, expected: fields.find(field => field.key === key).value, actual: "drift" }]);
  }
  assert.deepEqual(manualLiveConfigurationFailures({ config_fields: [...fields, fields.find(field => field.key === "approve.model")] }, options), [{ key: "approve.model", expected: "review", actual: null }]);
  const legacy = normalizeManualCase1Options(RAW);
  const legacyFields = fields.filter(field => !field.key.startsWith("approve.") && !field.key.startsWith("side_chat."))
    .map(field => field.key === "model.api_key_env" ? { ...field, value: "" } : field);
  assert.deepEqual(manualLiveConfigurationFailures({ config_fields: legacyFields }, legacy), []);
});

test("Case1 terminal predicate waits for exact idle owner and does not classify approval as product failure", () => {
  assert.equal(manualCase1TerminalDecision(terminal()), "completed");
  assert.equal(manualCase1TerminalDecision(terminal({ confirmation_visible: true, busy: true })), "approval");
  for (const change of [{ busy: true }, { post_run_refresh_pending: true }, { pending_async_operations: ["refresh"] },
    { workspace_path: "elsewhere" }, { task_activity_state: "running" }]) {
    assert.equal(manualCase1TerminalDecision(terminal(change)), "pending");
  }
  const { run_target, draft_target } = manualCompletionTargets(ID, TURN);
  for (const patch of [{ sessionId: TURN }, { workspacePath: "elsewhere" }, { ownerGeneration: 1 }]) {
    assert.equal(manualCase1TerminalDecision(terminal({ draft_target: { ...draft_target, ...patch } })), "pending");
  }
  for (const patch of [{ workspacePath: "elsewhere" }, { runtimeOwnerToken: "" }, { permissionConfirmationId: "42" },
    { expectedState: { ...run_target.expectedState, admissionRevision: "01" } }]) {
    assert.equal(manualCase1TerminalDecision(terminal({ run_target: { ...run_target, ...patch } })), "pending");
  }
  assert.equal(manualCase1TerminalDecision(terminal({ run_status_key: "failed" })), "failed");
  const stale = terminal();
  stale.session_usage = { count: 1, visible: true, text: "このチャットの累計: 未計測", title: "まだ記録されていません。", state: "missing" };
  assert.equal(manualCase1TerminalDecision(stale), "pending");
  assert.equal(manualCase1TerminalDecision({ ...stale, visible_fatal_count: 1 }), "failed");
  assert.equal(manualCase1TerminalDecision({ ...stale, projection: { ...stale.projection, run_status_key: "failed" } }), "failed");
  assert.equal(manualCase1TerminalDecision({ ...stale, projection: { ...stale.projection, confirmation_visible: true } }), "approval");
});

test("Case1 external unittest must execute at least one test and complete with exit zero", () => {
  assert.deepEqual(manualCase1UnittestResult({ outcome: { root_exit_code: 0 } }, "", TEST_OUTPUT), { exit_code: 0, test_count: 6, pass: true });
  assert.equal(manualCase1UnittestResult({ outcome: { root_exit_code: 0 } }, TEST_OUTPUT.replace("Ran 6", "Ran 0"), "").pass, false);
  assert.equal(manualCase1UnittestResult({ outcome: { root_exit_code: 1 } }, TEST_OUTPUT, "").pass, false);
  assert.equal(manualCase1UnittestResult({ outcome: { root_exit_code: 0 } }, "OK", "").pass, false);
});

test("Case1 public canonical projection preserves review evidence without inventing missing metrics or tool pairs", () => {
  const projection = { transcript_rows: [
    { row_kind: "user", body: "canonical request" },
    { row_kind: "work_summary_completed", body: "tool summary" },
    { row_kind: "assistant", body: "検証を終えました。" },
  ], file_change_rows: [{ path: "calculator.py" }], session_usage_label: "6 requests" };
  const history = manualCase1PublicHistory(projection);
  assert.deepEqual(history.users, ["canonical request"]);
  assert.deepEqual(history.assistants, ["検証を終えました。"]);
  assert.equal(history.work_summaries[0].body, "tool summary");
  assert.equal(history.metrics.session_usage_label, "6 requests");
  assert.equal(history.metrics.numeric_runtime_metrics, "unverified_not_available_in_public_projection");
  assert.equal(history.exact_tool_call_result_pairs, "unverified_not_available_in_public_projection");
  assert.equal(history.agent_unittest, "manual_public_evidence_review_pending");
  assert.deepEqual(manualCase1PublicHistory({}).users, []);
});

function transcript(prompt, sessionId = ID) {
  return `# CLI calculator\n\n> ${prompt.replaceAll("\n", "\n> ")}\n\n<details><summary>1 previous messages</summary>\n\n> Earlier assistant output.\n\n</details>\n\nConnection failed.\n\n<details><summary>実行情報</summary>\n\n- Workspace: \`C:/workspace\`\n- Session: \`${sessionId}\`\n- Provider: \`http://provider.invalid:1234/v1\`\n- Model: \`exact-model\`\n</details>\n`;
}

test("Case1 transcript restores the exported user quotation and matches the exact Session metadata", () => {
  const prompt = "Create the calculator.\n\n> Keep this literal quote.\n最後にテストしてください。";
  const expected = { pass: true, session_id: ID, user_prompt: prompt };
  assert.deepEqual(case1.manualCase1TranscriptResult(transcript(prompt), { sessionId: ID, prompt }), expected);
  assert.deepEqual(case1.manualCase1TranscriptResult(transcript(prompt).replaceAll("\n", "\r\n"), { sessionId: ID, prompt }), expected);
  for (const text of [
    transcript(prompt, TURN).replace("Connection failed.", `Connection failed for ${ID}.`),
    transcript(prompt, `prefix-${ID}-suffix`),
    transcript(prompt).replace(`- Session: \`${ID}\``, `- Session: \`${ID}\`\n- Session: \`${TURN}\``),
    transcript("Different request.").replace("Connection failed.", `> ${prompt.replaceAll("\n", "\n> ")}`),
    transcript(prompt).replace(`> ${prompt.replaceAll("\n", "\n> ")}`, prompt),
  ]) assert.equal(case1.manualCase1TranscriptResult(text, { sessionId: ID, prompt }).pass, false);
});

test("Case1 failed terminal preserves its first diagnostic and leaves downstream file/unittest checks unreached", () => {
  const value = case1.manualCase1MachinePredicates({
    terminal: terminal({ run_status_key: "failed", status_message: "provider connection failed", status_detail: "DNS returned no data" }),
    approval: false, prompt: "canonical request", history: { users: ["canonical request"] }, generated: [],
  });
  assert.deepEqual(value.failures, ["desktop-terminal-not-completed"]);
  assert.equal(value.run_external_unittest, false);
  assert.deepEqual(value.external_unittest, { status: "not_reached", reason: "desktop-terminal-not-completed" });
  assert.equal(value.diagnostics.status_message, "provider connection failed");
  assert.equal(value.diagnostics.status_detail, "DNS returned no data");
  const completed = case1.manualCase1MachinePredicates({ terminal: terminal(), approval: false,
    prompt: "canonical request", history: { users: ["canonical request"] }, generated: [] });
  assert.equal(completed.run_external_unittest, true);
  assert.deepEqual(completed.failures, ["missing-calculator.py", "missing-test_calculator.py"]);
  const approval = case1.manualCase1MachinePredicates({ terminal: terminal({ run_status_key: "cancelled" }), approval: true,
    prompt: "canonical request", history: { users: ["canonical request"] }, generated: [] });
  assert.deepEqual(approval.failures, []);
  assert.deepEqual(approval.external_unittest, { status: "not_reached", reason: "unreviewed-approval-operator-stopped" });
});

test("Case1 operator review retains the exact public owner and uses the existing local permission buttons", () => {
  const surface = terminal({ confirmation_visible: true, confirmation_id: "42", confirmation: {
    summary: "Run tests", details: ["python -m unittest"], remote: null,
  }, stop_target: { kind: "active_run", runtimeOwnerToken: "owner-a" } });
  const request = case1.manualCase1PermissionRequest(surface.projection);
  assert.equal(request.confirmation_id, "42");
  assert.equal(request.run_target.sessionId, ID);
  surface.projection.confirmation.details[0] = "changed";
  assert.deepEqual(request.request.details, ["python -m unittest"]);
  for (const [decision, action] of [["approve", "approve-permission"], ["deny", "abort-permission"], ["stop", "cancel-run"]]) {
    const locator = case1.manualCase1PermissionLocator(request, decision);
    assert.deepEqual(locator.identity, { tag: "BUTTON", action });
    if (decision === "stop") assert.match(locator.selector, /run-stop-button/);
    else assert.match(locator.selector, /\.permission-card\[data-permission-id="42"\] \.decision-actions/);
  }
  const remote = { ...request, confirmation_id: ID, request: { remote: { id: ID } } };
  for (const [decision, action] of [["approve", "approve"], ["deny", "deny"], ["stop", "abort"]]) {
    const locator = case1.manualCase1PermissionLocator(remote, decision);
    assert.equal(locator.identity.action, `${action}-permission`);
    assert.equal(locator.identity.focusKey, `permission:${ID}:${action}`);
    assert.ok(locator.selector.includes(`.permission-confirmation[data-permission-id="${ID}"]`));
  }
  assert.throws(() => case1.manualCase1PermissionRequest({ ...surface.projection, confirmation_id: "other" }));
  assert.throws(() => case1.manualCase1PermissionRequest({ ...surface.projection, run_target: { sessionId: "other" } }));
  assert.throws(() => case1.manualCase1PermissionLocator(request, "always-approve"));
});

test("Case1 prepare leaves workspace empty and uses fresh common fixture owners", async () => {
  const parent = fileURLToPath(new URL("../../../../project_sandbox/manual-case1-adapter-self-tests/", import.meta.url));
  await mkdir(parent, { recursive: true });
  const root = await mkdtemp(path.join(parent, "fixture-"));
  const paths = Object.fromEntries(["workspace", "config", "data", "prefs", "webview", "logs"].map(name => [name, path.join(root, name)]));
  await Promise.all(Object.values(paths).map(directory => mkdir(directory)));
  paths.config_file = path.join(paths.config, "config.toml");
  paths.prefs_file = path.join(paths.prefs, "desktop.toml");
  const records = [];
  const sink = { record: async (...args) => records.push(args) };
  try {
    const scenario = createManualCase1Scenario(RAW);
    assert.equal(scenario.id, "manual.case1");
    assert.equal(scenario.manualGate, "pending");
    assert.equal(scenario.databaseRequired, true);
    await scenario.prepare({ context: { root, paths }, sink, phase: "prepared" });
    assert.deepEqual(await readdir(paths.workspace), []);
    assert.deepEqual(await readdir(paths.data), []);
    assert.match(await readFile(paths.config_file, "utf8"), /access_mode = "auto_review"/);
    assert.equal(records.find(row => row[0] === "case1-input")[1].provider_owned, false);
    assert.equal(records.find(row => row[0] === "fixture-prepared")[1].identities.sentinel, null);
    await writeFile(path.join(paths.workspace, "unexpected.txt"), "not empty");
    await assert.rejects(createManualCase1Scenario(RAW).prepare({ context: { root, paths }, sink, phase: "prepared" }), error => error.code === "case1-not-fresh");
  } finally {
    assert.equal(path.dirname(path.resolve(root)).toLowerCase(), path.resolve(parent).toLowerCase());
    await rm(root, { recursive: true });
  }
});
