import crypto from "node:crypto";
import path from "node:path";
import { lstat, readFile, readdir } from "node:fs/promises";
import { waitForObservation, ManualObservationBudget, normalizeManualObservationTimeout } from "../core/deadline.mjs";
import { canonicalOptionalUlid, canonicalU64, canonicalUlid, canonicalWorkspace } from "../core/canonical_identity.mjs";
import { DesktopE2eError } from "../core/execution.mjs";
import { WebviewInput, assertTrustedProbeSequence, assertTrustedTextInsertion } from "./webview_input.mjs";
import { DesktopCommandProbe } from "./desktop_command_probe.mjs";
import { runWindowsExternalProcess } from "./windows_external_process.mjs";
import { operatorRequestFingerprint, waitForOperatorReview } from "./operator_review.mjs";
import { observeProviderTurnSurface, providerRenderedTerminalFailures } from "../scenarios/provider_restart.mjs";
import { observeRunNextTurnSurface, settledComposer } from "../scenarios/run_next_turn.mjs";
import { captureScenarioScreenshot, selectedNavigationIdentity } from "../scenarios/observations.mjs";

const MAX_OUTPUT_BYTES = 8 * 1024 * 1024;
const PROMPT = { selector: "section.composer textarea#prompt", identity: { tag: "TEXTAREA", id: "prompt" } };
const SEND = { selector: 'section.composer button[data-action="send"]', identity: { tag: "BUTTON", action: "send" } };
const EXPORT = { selector: 'header.topbar button[data-action="export-transcript"]', identity: { tag: "BUTTON", action: "export-transcript" } };
const sha256 = bytes => crypto.createHash("sha256").update(bytes).digest("hex");
const failure = (code, message, evidence) => new DesktopE2eError("product", code, message, evidence);

export function manualLiveSection(spec, heading, language = "text") {
  const normalized = spec.replaceAll("\r\n", "\n");
  const marker = `## ${heading}\n`;
  const sections = normalized.split(marker);
  if (sections.length !== 2) throw new TypeError("spec must contain one requested section");
  const section = sections[1].split(/^## /m)[0];
  const fence = `\x60\x60\x60${language}\n`;
  const start = section.indexOf(fence);
  const end = start === -1 ? -1 : section.indexOf("\n\x60\x60\x60", start + fence.length);
  if (start === -1 || end === -1 || section.indexOf(fence, start + fence.length) !== -1) throw new TypeError("spec must contain one fenced request");
  const value = section.slice(start + fence.length, end);
  if (!value) throw new TypeError("spec request must not be empty");
  return value;
}

export function manualLivePrompt(spec) { return manualLiveSection(spec, "Canonical user request"); }

export function normalizeManualLiveProviderBaseUrl(value) {
  let url;
  try { url = new URL(value); }
  catch { throw new TypeError("manual scenario requires a credential-free HTTP(S) endpoint ending in /v1"); }
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.search || url.hash
    || !/\/v1\/?$/u.test(url.pathname)) throw new TypeError("manual scenario requires a credential-free HTTP(S) endpoint ending in /v1");
  return url.href.replace(/\/$/, "");
}

export function normalizeManualLiveOptions(raw) {
  if (raw === null || typeof raw !== "object" || Array.isArray(raw)) throw new TypeError("manual scenario requires explicit options");
  const allowed = new Set(["provider_base_url", "model", "api_key_env", "python_executable", "approval_mode",
    "side_model", "side_api_key_env", "approve_model", "approve_api_key_env", "access_mode", "formal_verification", "observation_timeout_ms", "context_window"]);
  if (Object.keys(raw).some(key => !allowed.has(key))) throw new TypeError("unknown manual scenario option");
  const providerBaseUrl = normalizeManualLiveProviderBaseUrl(raw.provider_base_url);
  if (typeof raw.model !== "string" || !raw.model || raw.model !== raw.model.trim()
    || /[\u0000-\u001f\u007f]/u.test(raw.model) || Buffer.byteLength(raw.model) > 1024) throw new TypeError("manual scenario requires an exact bounded model ID");
  const apiKeyEnv = raw.api_key_env ?? "";
  if (typeof apiKeyEnv !== "string" || (apiKeyEnv !== "" && !/^[A-Za-z_][A-Za-z0-9_]{0,127}$/.test(apiKeyEnv))) throw new TypeError("api_key_env must be an environment variable name");
  const roles = {};
  for (const role of ["side", "approve"]) {
    const model = raw[`${role}_model`];
    const key = raw[`${role}_api_key_env`];
    if (model !== undefined && (typeof model !== "string" || !model || model !== model.trim()
      || /[\u0000-\u001f\u007f]/u.test(model) || Buffer.byteLength(model) > 1024)) throw new TypeError(`${role}_model must be an exact bounded model ID`);
    if (key !== undefined && (typeof key !== "string" || (key !== "" && !/^[A-Za-z_][A-Za-z0-9_]{0,127}$/.test(key)))) throw new TypeError(`${role}_api_key_env must be an environment variable name`);
    if (model !== undefined || key !== undefined) {
      roles[`${role}Model`] = model ?? raw.model;
      roles[`${role}ApiKeyEnv`] = key ?? "";
    }
  }
  if (typeof raw.python_executable !== "string" || !path.isAbsolute(raw.python_executable)
    || raw.python_executable.includes("\0")) throw new TypeError("manual scenario requires an absolute python_executable");
  const approvalMode = raw.approval_mode ?? "stop";
  if (!["stop", "operator"].includes(approvalMode)) throw new TypeError("approval_mode must be stop or operator");
  const accessMode = raw.access_mode === undefined ? "auto_review" : raw.access_mode;
  if (!accessLabels.has(accessMode)) throw new TypeError("access_mode must be auto_review or full_access");
  const formalVerification = raw.formal_verification === undefined ? false : raw.formal_verification;
  if (typeof formalVerification !== "boolean") throw new TypeError("formal_verification must be boolean");
  const contextWindow = raw.context_window;
  if (contextWindow !== undefined && (!Number.isInteger(contextWindow) || contextWindow < 1 || contextWindow > 4_294_967_295)) {
    throw new TypeError("context_window must be a positive u32 number");
  }
  const observationTimeoutMs = normalizeManualObservationTimeout(raw.observation_timeout_ms);
  return Object.freeze({ providerBaseUrl, model: raw.model, apiKeyEnv,
    pythonExecutable: raw.python_executable, approvalMode, accessMode, formalVerification, ...roles,
    ...(contextWindow === undefined ? {} : { contextWindow }),
    ...(observationTimeoutMs === undefined ? {} : { observationTimeoutMs }) });
}

export function manualLiveFixtureConfig(options) {
  const roles = ["side", "approve"].filter(role => options[`${role}Model`] !== undefined).map(role =>
    `[${role === "side" ? "side_chat" : role}]\nbase_url = ${JSON.stringify(options.providerBaseUrl)}\nmodel = ${JSON.stringify(options[`${role}Model`])}\nprovider_profile = "openai_compatible"\napi_key_env = ${JSON.stringify(options[`${role}ApiKeyEnv`])}\n\n`).join("");
  const mainKey = options.apiKeyEnv ? `api_key_env = ${JSON.stringify(options.apiKeyEnv)}\n` : "";
  return `[model]\nbase_url = ${JSON.stringify(options.providerBaseUrl)}\nmodel = ${JSON.stringify(options.model)}\nprovider_profile = "openai_compatible"\n${mainKey}context_window = ${options.contextWindow ?? 131072}\n\n${roles}[permissions]\naccess_mode = ${JSON.stringify(options.accessMode ?? "auto_review")}\n\n[multi_agent]\nenabled = false\n\n[docling]\nenabled = false\n\n[mcp]\nenabled = false\n`;
}

function manualLiveConfiguredFields(options) {
  const fields = [["permissions.access_mode", options.accessMode ?? "auto_review"]];
  if (options.contextWindow !== undefined) fields.push(["model.context_window", String(options.contextWindow)]);
  for (const [role, model, key] of [["model", options.model, options.apiKeyEnv],
    ["side_chat", options.sideModel, options.sideApiKeyEnv], ["approve", options.approveModel, options.approveApiKeyEnv]]) {
    if (model === undefined) continue;
    fields.push([`${role}.base_url`, options.providerBaseUrl], [`${role}.model`, model],
      [`${role}.provider_profile`, "openai_compatible"], [`${role}.api_key_env`, key ?? ""]);
  }
  return fields;
}

export function manualLiveConfigurationFailures(projection, options) {
  return manualLiveConfiguredFields(options).flatMap(([key, expected]) => {
    const rows = (projection?.config_fields ?? []).filter(field => field.key === key);
    const actual = rows.length === 1 ? rows[0].value : null;
    return actual === expected ? [] : [{ key, expected, actual }];
  });
}

// A matching session alone cannot prove that the draft belongs to this completed run.
export function manualCompletedOwnerMatches(p) {
  const run = p?.run_target, draft = p?.draft_target;
  return canonicalWorkspace(p?.workspace_path) && run?.workspacePath === p.workspace_path
    && draft?.workspacePath === p.workspace_path && canonicalU64(draft.ownerGeneration)
    && canonicalUlid(run.sessionId) && run.sessionId === draft.sessionId
    && typeof run.runtimeOwnerToken === "string" && run.runtimeOwnerToken.trim().length > 0
    && run.permissionConfirmationId === null && run.expectedState?.kind === "idle"
    && canonicalUlid(run.expectedState.latestTurnId) && canonicalU64(run.expectedState.admissionRevision);
}

function manualLiveProjectionTerminalDecision(surface) {
  const p = surface?.projection;
  if (p?.confirmation_visible === true) return "approval";
  if (surface?.visible_fatal_count > 0 || surface?.visible_recoverable_error_count > 0) return "failed";
  if (!p || p.busy !== false || p.post_run_refresh_pending !== false || p.background_mutation_pending !== false
    || p.async_polling_required !== false || !Array.isArray(p.pending_async_operations) || p.pending_async_operations.length !== 0) return "pending";
  if (["failed", "cancelled", "interrupted"].includes(p.run_status_key)) return "failed";
  if (p.run_status_key !== "completed") return "pending";
  return manualCompletedOwnerMatches(p) && p.task_activity_state === "idle"
    && p.composer_submit_mode === "new_request" && p.can_submit === true ? "completed" : "pending";
}

export function manualLiveTerminalDecision(surface) {
  const decision = manualLiveProjectionTerminalDecision(surface);
  return decision === "completed" && providerRenderedTerminalFailures(surface).length > 0 ? "pending" : decision;
}

export function manualLiveTurnObservationReady(surface, { previousConfirmationId = null, previousTurnId = null } = {}) {
  const decision = manualLiveTerminalDecision(surface);
  return decision !== "pending"
    && !(surface.projection?.confirmation_visible && surface.projection.confirmation_id === previousConfirmationId)
    && !(decision === "completed" && previousTurnId !== null
      && surface.projection.run_target.expectedState.latestTurnId === previousTurnId);
}

function manualLiveStopOwnerReady(surface, request) {
  const projection = surface?.projection;
  const stopped = request?.stop_target;
  const target = projection?.run_target;
  return stopped?.kind === "turn" && canonicalWorkspace(stopped.workspacePath)
    && canonicalUlid(stopped.sessionId) && canonicalUlid(stopped.turnId)
    && canonicalU64(stopped.admissionRevision)
    && projection?.busy === false && projection.confirmation_visible === false
    && projection.post_run_refresh_pending === false && projection.background_mutation_pending === false
    && projection.async_polling_required === false && Array.isArray(projection.pending_async_operations)
    && projection.pending_async_operations.length === 0 && projection.task_activity_state === "idle"
    && target?.workspacePath === stopped.workspacePath && target?.sessionId === stopped.sessionId
    && target.expectedState?.kind === "idle" && target.expectedState.latestTurnId === stopped.turnId
    && target.expectedState.admissionRevision === stopped.admissionRevision
    // A fresh Rust terminal can precede the frontend's removal of the Stop dialog.
    && surface.visible_dialog_count === 0 && surface.visible_modal_backdrop_count === 0;
}

export function manualLiveStopObservationReady(surface, request) {
  return manualLiveStopOwnerReady(surface, request) && providerRenderedTerminalFailures(surface).length === 0;
}

export function manualLiveUnittestResult(processResult, stdout, stderr) {
  const text = `${stdout}\n${stderr}`;
  const runs = [...text.matchAll(/^Ran (\d+) tests? in .+$/gm)];
  const testCount = runs.length === 1 ? Number(runs[0][1]) : null;
  return { exit_code: processResult?.outcome?.root_exit_code ?? null, test_count: testCount,
    pass: processResult?.outcome?.root_exit_code === 0 && testCount > 0 && /^OK\s*$/m.test(text) };
}

export function manualLiveHistory(projection) {
  const rows = Array.isArray(projection?.transcript_rows) ? projection.transcript_rows : [];
  return { source: "canonical_desktop_projection",
    users: rows.filter(row => row.row_kind === "user").map(row => row.body),
    assistants: rows.filter(row => row.row_kind === "assistant").map(row => row.body),
    work_summaries: rows.filter(row => row.row_kind?.startsWith("work_summary")), file_changes: projection?.file_change_rows ?? [],
    metrics: { source: "desktop_display", session_usage_label: projection?.session_usage_label ?? null,
      session_usage_title: projection?.session_usage_title ?? null, token_meter_label: projection?.token_meter_label ?? null,
      token_meter_title: projection?.token_meter_title ?? null, numeric_runtime_metrics: "unverified_not_available_in_public_projection" },
    agent_unittest: "manual_public_evidence_review_pending", exact_tool_call_result_pairs: "unverified_not_available_in_public_projection" };
}

export function manualLiveTranscriptResult(markdown, { sessionId, prompt }) {
  const text = markdown.replaceAll("\r\n", "\n");
  const quote = text.match(/^# [^\n]*\n\n(> [^\n]*(?:\n> [^\n]*)*)\n\n/);
  const userPrompt = quote?.[1].split("\n").map(line => line.slice(2)).join("\n") ?? null;
  const metadataStart = text.lastIndexOf("<details><summary>実行情報</summary>\n\n");
  const metadata = metadataStart === -1 ? null : text.slice(metadataStart).match(/^<details><summary>実行情報<\/summary>\n\n([\s\S]*)\n<\/details>\n?$/);
  const sessions = metadata ? [...metadata[1].matchAll(/^- Session: `([^`\n]+)`$/gm)] : [];
  const exportedSessionId = sessions.length === 1 && canonicalUlid(sessions[0][1]) ? sessions[0][1] : null;
  return { pass: canonicalUlid(sessionId) && exportedSessionId === sessionId && userPrompt === prompt,
    session_id: exportedSessionId, user_prompt: userPrompt };
}

export function manualLivePermissionRequest(projection) {
  if (projection?.confirmation_visible !== true || projection.confirmation === null
    || typeof projection.confirmation !== "object" || Array.isArray(projection.confirmation)
    || (!canonicalU64(projection.confirmation_id) && !canonicalUlid(projection.confirmation_id))
    || !canonicalUlid(projection.run_target?.sessionId)) throw new DesktopE2eError("harness", "case1-review-owner", "permission review has no exact public owner", {});
  return structuredClone({ confirmation_id: projection.confirmation_id, request: projection.confirmation,
    run_target: projection.run_target, stop_target: projection.stop_target });
}

export function manualLivePermissionLocator(request, decision) {
  if (!["approve", "stop", "deny"].includes(decision)) throw new TypeError("unknown operator decision");
  const remote = Boolean(request.request?.remote);
  const action = decision === "approve" ? "approve-permission" : decision === "deny"
    ? remote ? "deny-permission" : "abort-permission" : remote ? "abort-permission" : "cancel-run";
  if (!remote) {
    const control = `button[data-action="${action}"]`;
    const selector = decision === "stop" ? `section.run-strip ${control}.run-stop-button[aria-label="メインチャットを停止"]`
      : `.permission-card[data-permission-id="${request.confirmation_id}"] .decision-actions ${control}`;
    return { selector, identity: { tag: "BUTTON", action } };
  }
  const focusAction = action.split("-")[0];
  return { selector: `.permission-confirmation[data-permission-id="${request.confirmation_id}"] button[data-action="${action}"][data-permission-action]`,
    identity: { tag: "BUTTON", action, focusKey: `permission:${request.confirmation_id}:${focusAction}` } };
}

export async function manualLiveClick(input, locator, sink, action, { owner = "scenario:manual.case1", stem = "case1", observationBudget = null } = {}) {
  const before = await input.snapshotProbe();
  const beforeDispatch = observationBudget !== null && ["send", "approve-permission"].includes(locator.identity.action)
    ? () => {
      if (locator.identity.action === "send") observationBudget.beginOnce();
      observationBudget.assertRemaining(action);
    } : null;
  const target = await input.click(locator, beforeDispatch === null ? undefined : { beforeDispatch });
  const events = assertTrustedProbeSequence(await input.snapshotProbe(before.sequence), {
    afterSequence: before.sequence, expected: [{ type: "click", identity: locator.identity }] });
  const result = { action, target, events };
  await sink.record(`${stem}-trusted-action`, result, { phase: "executing", owner });
  return result;
}

const accessLabels = new Map([["auto_review", "代理で承認"], ["full_access", "フルアクセス"]]);

async function observeManualModes(driver) {
  return driver.evaluate(`(async () => {
    const state = await window.__TAURI_INTERNALS__.invoke("desktop_state");
    const visible = selector => {
      const buttons = [...document.querySelectorAll(selector)].filter(el => el.getClientRects().length && getComputedStyle(el).visibility === "visible");
      return buttons.length === 1 ? buttons[0] : null;
    };
    const access = visible('button[data-session-settings-trigger="access"], button[data-action="toggle-access"]');
    const verification = visible('button[data-action="formal-verification"]');
    const dialog = document.querySelector('[data-modal="formal-verification"]');
    return { access: state.access_label, label: access?.innerText.trim(), mode: state.formal_verification,
      checked: verification?.getAttribute("aria-checked"), target: state.draft_target,
      dialog: !!dialog, canEnable: !!dialog?.querySelector('button[data-action="enable-verification"]:enabled') };
  })()`);
}

export function manualModesMatch(actual, { accessMode = "auto_review", formalVerification = false }) {
  return canonicalWorkspace(actual?.target?.workspacePath) && canonicalU64(actual.target.ownerGeneration)
    && canonicalOptionalUlid(actual.target.sessionId)
    && accessLabels.has(accessMode) && actual.access === accessMode && actual.label === accessLabels.get(accessMode)
    && actual.mode === formalVerification && actual.checked === String(formalVerification) && actual.dialog === false;
}

export async function requireScriptedModes(driver, formalVerification = false) {
  const current = await observeManualModes(driver);
  if (!manualModesMatch(current, { formalVerification })) {
    throw new DesktopE2eError("product", "scripted-modes-mismatch", "Unexpected effective or visible modes before Send", current);
  }
}

// Verification locks on activation. Never change an existing conversation to satisfy a fixture.
export async function prepareManualModes({ driver, input, sink, options, owner, stem }) {
  const initial = await observeManualModes(driver);
  const sameTarget = value => value.target?.workspacePath === initial.target.workspacePath
    && value.target.ownerGeneration === initial.target.ownerGeneration && value.target.sessionId === initial.target.sessionId;
  if (options.formalVerification && initial.mode === false && initial.target?.sessionId === null
      && manualModesMatch(initial, { ...options, formalVerification: false })) {
    const click = action => manualLiveClick(input, { selector: `button[data-action="${action}"]`,
      identity: { tag: "BUTTON", action } }, sink, action, { owner, stem });
    await click("formal-verification");
    await waitForObservation({ label: "Verification confirmation", timeoutMs: 7000, retrySampleErrors: false,
      sample: () => observeManualModes(driver), accept: value => sameTarget(value) && value.canEnable && value.mode === false });
    await click("enable-verification");
    await waitForObservation({ label: "Verification enabled", timeoutMs: 7000, retrySampleErrors: false,
      sample: () => observeManualModes(driver), accept: value => sameTarget(value) && manualModesMatch(value, options) });
  } else if (!manualModesMatch(initial, options)) {
    throw failure("manual-mode-mismatch", "Approval or verification differs from the requested mode", initial);
  }
  return async () => {
    const actual = await observeManualModes(driver);
    await sink.record(`${stem}-before-send-modes`, actual, { phase: "executing", owner });
    if (!sameTarget(actual) || !manualModesMatch(actual, options)) {
      throw failure("manual-mode-changed", "Target or mode changed before Send", actual);
    }
  };
}

export async function manualLiveGeneratedFiles(context, sink, evidenceStem = "case1/generated", capturePaths = ["calculator.py", "test_calculator.py"]) {
  const files = [];
  async function visit(directory) {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      const candidate = path.join(directory, entry.name);
      const relative = path.relative(context.paths.workspace, candidate).replaceAll("\\", "/");
      if (entry.isSymbolicLink()) { files.push({ path: relative, symbolic_link: true }); continue; }
      if (entry.isDirectory()) await visit(candidate);
      else if (entry.isFile()) {
        const item = await lstat(candidate);
        if (item.size > MAX_OUTPUT_BYTES) { files.push({ path: relative, size_bytes: item.size, capture: "too_large" }); continue; }
        const bytes = await readFile(candidate);
        const source = capturePaths.includes(relative) ? await sink.writeBytes(`${evidenceStem}/${relative}`, bytes) : null;
        files.push({ path: relative, size_bytes: bytes.length, sha256: sha256(bytes), source });
      }
    }
  }
  await visit(context.paths.workspace);
  return files.sort((left, right) => left.path.localeCompare(right.path));
}

export async function manualLiveExternalProcess({ context, sink, options, label, args, owner = "scenario:manual.case1", stem = "case1", phase = "executing", observationBudget = null }) {
  const stdoutPath = path.join(context.paths.logs, `${label}.stdout.log`);
  const stderrPath = path.join(context.paths.logs, `${label}.stderr.log`);
  const excluded = ["temp", "tmp", "tmpdir", options.apiKeyEnv, options.sideApiKeyEnv, options.approveApiKeyEnv]
    .filter(value => typeof value === "string").map(value => value.toLowerCase());
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !excluded.includes(key.toLowerCase())));
  Object.assign(env, { PYTHONUTF8: "1", PYTHONDONTWRITEBYTECODE: "1", TEMP: context.paths.logs, TMP: context.paths.logs, TMPDIR: context.paths.logs });
  const result = await runWindowsExternalProcess({ executionRoot: context.root, executable: options.pythonExecutable, args,
    cwd: context.paths.workspace, env, stdoutPath, stderrPath,
    timeoutMs: observationBudget?.assertRemaining(label, 120_000) ?? 120_000, maxOutputBytes: MAX_OUTPUT_BYTES, label });
  const captures = await Promise.all([[stdoutPath, result.output.stdout], [stderrPath, result.output.stderr]].map(async ([candidate, expected]) => {
    const bytes = await readFile(candidate);
    if (bytes.length !== expected.size_bytes || sha256(bytes) !== expected.sha256) throw new DesktopE2eError("harness", "case1-external-output-changed", "external output changed after Job settlement", { candidate });
    return { text: bytes.toString("utf8"), evidence: await sink.writeBytes(`${stem}/external/${path.basename(candidate)}`, bytes) };
  }));
  await sink.record(`${stem}-external-process`, { label, process: result, stdout: captures[0].evidence, stderr: captures[1].evidence }, { phase, owner });
  return { result, stdout: captures[0].text, stderr: captures[1].text };
}

export function manualLiveManifestDiff(before, after) {
  const old = new Map(before.filter(row => !row.path.startsWith(".moyai/") && !row.path.split("/").includes("__pycache__")).map(row => [row.path, row]));
  const next = new Map(after.filter(row => !row.path.startsWith(".moyai/") && !row.path.split("/").includes("__pycache__")).map(row => [row.path, row]));
  return [...new Set([...old.keys(), ...next.keys()])].filter(name =>
    !old.has(name) || !next.has(name) || old.get(name).sha256 !== next.get(name).sha256
      || old.get(name).size_bytes !== next.get(name).size_bytes || old.get(name).symbolic_link !== next.get(name).symbolic_link).sort();
}

function exportStatus(message) {
  const refusals = new Map([
    ["transcript export cannot start while another operation is active", "operation-active"],
    ["select a session before exporting transcript", "selection-required"],
    ["transcript export target is no longer available", "target-unavailable"],
    ["open transcript has no rows to export", "empty-transcript"],
  ]);
  if (refusals.has(message)) return { kind: refusals.get(message), message };
  if (message?.startsWith("transcript markdown export failed: ")) return { kind: "write-failed", message: "transcript markdown export failed: [detail omitted]" };
  if (message?.startsWith("会話をMarkdownで保存しました: ")) return { kind: "saved", message: "会話をMarkdownで保存しました: [path omitted]" };
  // Unknown status, titles, transcript text and config values are not needed to identify the export owner.
  return { kind: "other", message: null, sha256: typeof message === "string" ? sha256(message) : null };
}

function exportState(surface) {
  const p = surface?.projection;
  const target = value => value == null ? null : ({ workspacePath: value.workspacePath ?? null,
    sessionId: value.sessionId ?? null, runtimeOwnerToken: value.runtimeOwnerToken ?? null,
    expectedState: value.expectedState == null ? null : { kind: value.expectedState.kind ?? null,
      latestTurnId: value.expectedState.latestTurnId ?? null, admissionRevision: value.expectedState.admissionRevision ?? null } });
  return { workspace_path: p?.workspace_path ?? null,
    selected_session_id: selectedNavigationIdentity(p).session_id,
    run_target: target(p?.run_target), draft_target: target(p?.draft_target),
    composer: { count: surface?.composer?.count ?? null, visible: surface?.composer?.visible ?? null,
      run_target: target(surface?.composer?.run_target) },
    status: exportStatus(p?.status_message), run_status_key: p?.run_status_key ?? null,
    busy: p?.busy ?? null, navigation_loading: p?.navigation_loading ?? null,
    post_run_refresh_pending: p?.post_run_refresh_pending ?? null,
    history_export_enabled: p?.history_export_enabled ?? null };
}

function exportDiagnosticError(error) {
  return { code: error?.code ?? null, name: error?.name ?? "Error",
    message_sha256: sha256(String(error?.message ?? error)) };
}

function exportOwnerKnown(state, workspace, sessionId) {
  const sameWorkspace = value => typeof value === "string" && path.resolve(value) === path.resolve(workspace);
  return sameWorkspace(state?.workspace_path)
    && state.busy === false && state.navigation_loading === false && state.post_run_refresh_pending === false
    && state.composer.count === 1 && state.composer.visible === true
    && state.run_target?.expectedState?.kind === "idle" && canonicalUlid(state.run_target.expectedState.latestTurnId)
    && canonicalU64(state.run_target.expectedState.admissionRevision)
    && JSON.stringify(state.run_target) === JSON.stringify(state.composer.run_target)
    && [state.run_target, state.draft_target, state.composer.run_target].every(target =>
      sameWorkspace(target?.workspacePath) && target.sessionId === sessionId);
}

export async function manualLiveExportTranscript({ context, driver, input, sink, sessionId, prompt, owner = "scenario:manual.case1", stem = "case1", observationBudget = null },
  { wait = waitForObservation } = {}) {
  const directory = path.join(context.paths.workspace, ".moyai", "transcript-exports");
  const list = async () => {
    try {
      const item = await lstat(directory);
      if (!item.isDirectory() || item.isSymbolicLink()) throw failure("case1-export-directory", "transcript export directory is not a physical directory", { directory });
      return (await readdir(directory, { withFileTypes: true })).filter(row => row.isFile() && !row.isSymbolicLink() && row.name.endsWith(".md"));
    } catch (error) { if (error.code === "ENOENT") return []; throw error; }
  };
  if ((await list()).length !== 0) throw failure("case1-export-not-fresh", "fresh workspace already contains transcript exports", {});
  observationBudget?.assertRemaining("Manual transcript export");
  if (typeof driver?.evaluate !== "function" || !canonicalUlid(sessionId)) throw new DesktopE2eError("harness", "manual-export-observer", "transcript export requires its public driver and exact session owner", {});
  const capture = async () => {
    try {
      const observed = await wait({ label: "Manual transcript export public state", timeoutMs: 1000,
        retrySampleErrors: false, sample: async () => exportState(await observeProviderTurnSurface(driver)), accept: () => true });
      return { state: observed.value, error: null };
    } catch (error) { return { state: null, error: exportDiagnosticError(error) }; }
  };
  const before = await capture();
  await sink.record(`${stem}-export-observation`, { before }, { phase: "executing", owner });
  let observed, acquiredError = null, trustedClick = false, timeoutMs = null;
  try {
    await manualLiveClick(input, EXPORT, sink, "export-transcript", { owner, stem });
    trustedClick = true;
    timeoutMs = observationBudget?.assertRemaining("Manual transcript export", 10_000) ?? 10_000;
    observed = await wait({ label: "Manual transcript export", timeoutMs, pollMs: 100,
      retrySampleErrors: false, sample: list, accept: rows => rows.length === 1 });
  } catch (error) { acquiredError = error; }
  const diagnostics = { before, after: await capture(), trusted_click: trustedClick, timeout_ms: timeoutMs };
  let evidenceError = null;
  try {
    await sink.record(`${stem}-export-observation`, { ...diagnostics,
      acquisition: acquiredError === null ? "acquired" : "failed",
      error: acquiredError === null ? null : exportDiagnosticError(acquiredError) }, { phase: "executing", owner });
  } catch (error) { evidenceError = exportDiagnosticError(error); }
  if (acquiredError !== null) {
    const evidence = { original_error: exportDiagnosticError(acquiredError), observation: acquiredError.evidence ?? null, export: diagnostics,
      ...(evidenceError === null ? {} : { evidence_capture_error: evidenceError }) };
    let failureOwner = acquiredError.owner ?? "harness", code = acquiredError.code ?? "manual-export-acquisition";
    let message = acquiredError.message;
    const knownOwner = trustedClick && evidenceError === null && before.error === null && diagnostics.after.error === null
      && exportOwnerKnown(before.state, context.paths.workspace, sessionId)
      && exportOwnerKnown(diagnostics.after.state, context.paths.workspace, sessionId)
      && JSON.stringify(before.state.run_target) === JSON.stringify(diagnostics.after.state.run_target);
    if (knownOwner && code === "observation-timeout" && Array.isArray(evidence.observation?.last_value)
      && evidence.observation.last_value.length === 0 && evidence.observation.last_error === null) {
      if (canonicalUlid(before.state.selected_session_id) && before.state.selected_session_id !== sessionId
        && before.state.selected_session_id === diagnostics.after.state.selected_session_id) {
        failureOwner = "product"; code = "manual-export-owner-mismatch"; message = "transcript export selection differs from the acquired current session";
      } else if (!["saved", "other"].includes(diagnostics.after.state.status.kind)
        && before.state.status.kind !== diagnostics.after.state.status.kind) {
        failureOwner = "product"; code = "manual-export-rejected"; message = "the acquired public export action was explicitly rejected";
      }
    }
    if (evidenceError !== null) failureOwner = "harness";
    throw new DesktopE2eError(failureOwner, code, message, evidence);
  }
  if (evidenceError !== null) throw new DesktopE2eError("harness", "manual-export-evidence", "transcript was acquired but export diagnostic evidence could not be saved", { export: diagnostics, evidence_capture_error: evidenceError });
  const candidate = path.join(directory, observed.value[0].name);
  const bytes = await readFile(candidate);
  if (!manualLiveTranscriptResult(bytes.toString("utf8"), { sessionId, prompt }).pass) throw failure("case1-export-content", "canonical transcript does not preserve this session and prompt", { candidate, sessionId });
  return { source_path: candidate, evidence: await sink.writeBytes(`${stem}/transcript/${path.basename(candidate)}`, bytes) };
}

export class ManualLiveSession {
  constructor({ context, driver, sink, options, owner, stem, capturePaths = ["calculator.py", "test_calculator.py"],
    now = () => Date.now(), operatorReview = waitForOperatorReview }) {
    Object.assign(this, { context, driver, sink, options, owner, stem, capturePaths, input: null, commands: null, lastTerminal: null });
    this.observationBudget = new ManualObservationBudget({ timeoutMs: options.observationTimeoutMs, now });
    this.operatorReview = operatorReview;
  }
  async open() {
    const initial = await observeProviderTurnSurface(this.driver);
    const failures = manualLiveConfigurationFailures(initial.projection, this.options);
    if (failures.length) throw failure(`${this.stem}-role-config`, "manual case role connections or access mode differ from explicit inputs", { failures });
    await this.sink.record(`${this.stem}-role-config`, { fields: manualLiveConfiguredFields(this.options).map(([key, expected]) => ({ key, value: expected })),
      config_target: structuredClone(initial.projection.config_target),
      observation: "public_config_projection", provider_traffic: "not_observed_by_this_check" }, { phase: "executing", owner: this.owner });
    this.input = new WebviewInput(this.driver, { probeId: `manual-${this.stem}-input` });
    await this.input.installProbe();
    this.commands = new DesktopCommandProbe(this.driver, { probeId: `manual-${this.stem}-permission`, commands: ["answer_permission", "cancel_run"] });
    await this.commands.install();
  }
  async send(prompt, { stage = null } = {}) {
    const { context, driver: cdp, sink, options, owner: OWNER } = this;
    const prefix = stage === null ? this.stem : `${this.stem}-${stage}`;
    const state = { input: this.input, commands: this.commands, prompt };
    const previousTurnId = this.lastTerminal?.run_target?.expectedState?.latestTurnId ?? null;
    const click = (...args) => manualLiveClick(...args, { owner: this.owner, stem: prefix, observationBudget: this.observationBudget });
    const generatedFiles = (...args) => manualLiveGeneratedFiles(...args, this.capturePaths);
    this.observationBudget.assertRemaining(`${prefix} next request`);
    if (this.lastTerminal !== null) {
      await waitForObservation({ label: "Manual continuation composer settles", timeoutMs: this.observationBudget.assertRemaining("Manual continuation composer settles", 10000), retrySampleErrors: false,
        sample: () => observeRunNextTurnSurface(cdp), accept: value => settledComposer(value)
          && value.projection.run_target.sessionId === this.lastTerminal.run_target.sessionId });
    }
    const checkModes = await prepareManualModes({ driver: cdp, input: state.input, sink, options, owner: OWNER, stem: prefix });
        await click(state.input, PROMPT, sink, "focus-canonical-prompt");
        const before = await state.input.snapshotProbe();
        await state.input.insertText(PROMPT, state.prompt);
        const typing = assertTrustedTextInsertion(await state.input.snapshotProbe(before.sequence), { afterSequence: before.sequence, identity: PROMPT.identity, text: state.prompt });
        await waitForObservation({ label: `${prefix} prompt ready`, timeoutMs: this.observationBudget.assertRemaining(`${prefix} prompt ready`, 10_000), retrySampleErrors: false, sample: () => observeProviderTurnSurface(cdp), accept: value => value.prompt?.value === state.prompt && value.send?.enabled === true });
        await checkModes();
        this.observationBudget.assertRemaining(`${prefix} Send`);
        const send = await click(state.input, SEND, sink, "send-canonical-prompt");
        await captureScenarioScreenshot({ cdp, sink, name: `${prefix}-request-sent`, owner: OWNER });
        await sink.record(`${prefix}-prompt-sent`, { typing, send, prompt: state.prompt, observation_budget: this.observationBudget.snapshot() }, { phase: "executing", owner: OWNER });
        let firstRenderDiscrepancyAt = null;
        const renderEvidence = surface => ({
          projection: { run_target: surface.projection.run_target,
            session_usage_label: surface.projection.session_usage_label,
            session_usage_title: surface.projection.session_usage_title,
            session_usage_state: surface.projection.session_usage_state },
          composer: surface.composer, session_usage: surface.session_usage,
          failures: providerRenderedTerminalFailures(surface),
        });
        const sampleTerminal = async ownerReady => {
          const surface = await observeProviderTurnSurface(cdp);
          if (firstRenderDiscrepancyAt === null && ownerReady(surface)
            && providerRenderedTerminalFailures(surface).length > 0) {
            firstRenderDiscrepancyAt = new Date().toISOString();
            await sink.record(`${prefix}-terminal-render`, { status: "discrepancy", ...renderEvidence(surface) },
              { phase: "executing", owner: OWNER, at: firstRenderDiscrepancyAt });
          }
          return surface;
        };
        const recordRenderedSettlement = surface => sink.record(`${prefix}-terminal-render`, {
          status: "settled", first_discrepancy_at: firstRenderDiscrepancyAt, ...renderEvidence(surface),
        }, { phase: "executing", owner: OWNER });
        const waitTerminal = async previousId => {
          const observed = await waitForObservation({ label: `${prefix} completion or review request`,
            timeoutMs: this.observationBudget.assertRemaining(`${prefix} completion or review request`), pollMs: 500, retrySampleErrors: false,
            sample: () => sampleTerminal(value => manualLiveProjectionTerminalDecision(value) === "completed"
              && value.projection.run_target.expectedState.latestTurnId !== previousTurnId),
            accept: value => manualLiveTurnObservationReady(value,
              { previousConfirmationId: previousId, previousTurnId }) });
          this.observationBudget.assertRemaining(`${prefix} acquired terminal or review request`);
          if (manualLiveTerminalDecision(observed.value) === "completed") await recordRenderedSettlement(observed.value);
          return observed;
        };
        let observed = await waitTerminal(null);
        let approval = false;
        let reviewStopReason = null;
        const approvals = [];
        while (manualLiveTerminalDecision(observed.value) === "approval") {
          const confirmationId = observed.value.projection.confirmation_id;
          // The Rust request can arrive before WebView paints the matching dialog.
          const label = `${prefix} permission dialog for request ${confirmationId}`;
          observed = await waitForObservation({
            label, timeoutMs: this.observationBudget.assertRemaining(label, 10_000), retrySampleErrors: false,
            sample: () => observeProviderTurnSurface(cdp),
            accept: surface => surface.visible_permission_id === confirmationId
              && surface.projection?.confirmation_visible === true
              && surface.projection.confirmation_id === confirmationId,
          });
          const request = manualLivePermissionRequest(observed.value.projection);
          const number = approvals.length + 1;
          const requestSha256 = operatorRequestFingerprint(request);
          const screenshot = await captureScenarioScreenshot({ cdp, sink, name: `${prefix}-approval-${number}-request`, owner: OWNER });
          const evidence = await sink.writeJson(`${prefix}/approvals/${number}-request.json`, { ...request, request_sha256: requestSha256 });
          const commandsBefore = await state.commands.snapshot();
          if (commandsBefore.calls.some(row => row.command === "answer_permission" && row.args?.confirmationId === request.confirmation_id)) throw new DesktopE2eError("harness", "case1-review-replayed", "this confirmation already has a GUI decision", {});
          const pendingEvidence = await sink.writeJson(`${prefix}/approvals/${number}-pending.json`, {
            surface: observed.value, history: manualLiveHistory(observed.value.projection),
            generated: await generatedFiles(context, sink, `${prefix}/approvals/${number}/generated`), commands_before_decision: commandsBefore,
            observation: "permission pending; no GUI decision for this confirmation has been sent",
          });
          const item = { ...request, request_sha256: requestSha256, evidence, pending_evidence: pendingEvidence, screenshot };
          approvals.push(item);
          await sink.record(`${prefix}-approval-awaiting-review`, item, { phase: "executing", owner: OWNER });
          const reviewed = options.approvalMode === "operator"
            ? await this.operatorReview(request, { timeoutMs: this.observationBudget.assertRemaining(`${prefix} operator review`, 5 * 60 * 1000),
              evidence: { request: evidence, pending: pendingEvidence, screenshot } })
            : { status: "not_decided", reason: "default-stop" };
          item.operator_review = reviewed;
          const current = await observeProviderTurnSurface(cdp);
          if (operatorRequestFingerprint(manualLivePermissionRequest(current.projection)) !== requestSha256) throw new DesktopE2eError("harness", "case1-review-stale", "reviewed permission request or owner changed before GUI decision", { request, current });
          const decision = !this.observationBudget.expired && reviewed.status === "decided" ? reviewed.decision : "stop";
          const locator = manualLivePermissionLocator(request, decision);
          await click(state.input, locator, sink, `operator-${decision}-permission`);
          const commandsAfter = await waitForObservation({ label: "Case1 exact permission GUI command", timeoutMs: 5000, retrySampleErrors: false,
            sample: () => state.commands.snapshot(commandsBefore.sequence), accept: value => value.calls.length === 1 });
          if (locator.identity.action !== "cancel-run") {
            const expectedDecision = decision === "approve" ? "approved" : decision === "deny" && request.request?.remote ? "denied" : "abort";
            const call = commandsAfter.value.calls[0];
            if (call.command !== "answer_permission" || call.args?.confirmationId !== request.confirmation_id || call.args?.decision !== expectedDecision) throw new DesktopE2eError("harness", "case1-review-command", "GUI permission command did not address the reviewed confirmation", { request, call });
          } else {
            const call = commandsAfter.value.calls[0];
            if (call.command !== "cancel_run" || JSON.stringify(call.args?.expectedTarget) !== JSON.stringify(request.stop_target)) throw new DesktopE2eError("harness", "case1-review-stop-owner", "GUI Stop did not address the reviewed runtime owner", { request, call });
          }
          item.commands_after_decision = commandsAfter.value;
          await sink.record(`${prefix}-approval-decision`, item, { phase: "executing", owner: OWNER });
          if (decision === "approve") { observed = await waitTerminal(request.confirmation_id); continue; }
          approval = true;
          reviewStopReason = this.observationBudget.expired ? "observation-timeout" : reviewed.status === "decided" ? `operator-${decision}` : reviewed.reason;
          observed = await waitForObservation({ label: `${prefix} operator Stop terminal`, timeoutMs: 30_000, pollMs: 100,
            retrySampleErrors: false, sample: () => sampleTerminal(value => manualLiveStopOwnerReady(value, request)),
            accept: value => manualLiveStopObservationReady(value, request) });
          await recordRenderedSettlement(observed.value);
          break;
        }
        const terminal = observed.value;

    this.lastTerminal = structuredClone(terminal.projection);
    return { terminal, approvals, incomplete: approval, incompleteReason: reviewStopReason };
  }
  async close() {
    const observation = { ...this.observationBudget.snapshot(), status: this.observationBudget.timeoutMs === null
      ? "unbounded" : this.observationBudget.expired ? "timed_out_incomplete" : "within_budget" };
    let observationError = null;
    try {
      await this.sink.writeJson(`${this.stem}/observation-budget.json`, observation);
      await this.sink.record(`${this.stem}-observation-budget`, observation, { phase: "executing", owner: this.owner });
    } catch (error) { observationError = error; }
    const result = { input: null, commands: null };
    if (this.commands !== null) { try { result.commands = await this.commands.remove(); } catch (error) { result.commands = { failure: error.message }; } }
    if (this.input !== null) { try { result.input = await this.input.cleanup(); } catch (error) { result.input = { failure: error.message }; } }
    if (observationError !== null) throw observationError;
    return result;
  }
}
