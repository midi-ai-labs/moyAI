import crypto from "node:crypto";
import path from "node:path";
import { lstat, readFile } from "node:fs/promises";

import { waitForObservation } from "../core/deadline.mjs";
import { prepareManualModes } from "../drivers/manual_live_session.mjs";
import { expectedConfigCommandValues } from "../core/config_command_values.mjs";
import { DesktopE2eError } from "../core/execution.mjs";
import { case52RestartContinuityFailures } from "../case5_2_predicates.mjs";
import {
  DesktopCommandProbe,
  assertExactDesktopCommandSequence,
} from "../drivers/desktop_command_probe.mjs";
import {
  WebviewInput,
  assertTrustedProbeSequence,
  assertTrustedTextInsertion,
} from "../drivers/webview_input.mjs";
import { prepareDesktopFixture } from "./fixture.mjs";
import { captureScenarioScreenshot } from "./observations.mjs";
import { acquireInteractiveShell, requestGracefulExit } from "./shell_baseline.mjs";
import { configureSideChat } from "./case5_2.mjs";
import {
  case52Stage5MainMatches,
  case52Stage5MainSnapshot,
  executeCase52SideChatStage,
} from "./case5_2_side_chat.mjs";
import { observeSideChatQuoteSurface, surfaceHasNoErrors } from "./side_chat_quote.mjs";

const OWNER = "scenario:manual.provider-openai-compatible";
const PROFILE = "openai_compatible";
const EMPTY_API_KEY_ENV = "";
const BASELINE_BASE_URL = "http://127.0.0.1:9/v1";
const BASELINE_MODEL = "moyai-e2e-provider-before-save";
const BASELINE_PROFILE = "lm_studio";
const BASELINE_API_KEY_ENV = "MOYAI_E2E_UNUSED_PROVIDER_KEY";
const SENTINEL_NAME = "E2E_PROVIDER_OPENAI_COMPATIBLE.txt";
const SETTINGS_STABILITY_MS = 500;
const LIVE_TURN_TIMEOUT_MS = 420_000;
const OPENAI_CHAT_TEMPLATE_CONTROL_TOKENS = Object.freeze(["<|im_start|>", "<|im_end|>"]);

export const PROVIDER_OPENAI_COMPATIBLE_PROMPT = "接続確認です。必ず built-in の current_time ツールを引数 {} でちょうど1回だけ呼び出してください。その結果に含まれる local、utc、timezone の値をそのまま使い、回答を必ず「接続確認完了：local=... / utc=... / timezone=... です。」という日本語の1文にしてください（... はそれぞれの実値に置き換えてください）。ファイル操作、shell、他のツールは使わないでください。";

export function providerConnectionLiveSideChatQuestion(time) {
  if (typeof time?.unixMs !== "string" || !/^[0-9]+$/u.test(time.unixMs)) {
    throw new TypeError("provider live Side Chat question requires the main current_time unix_ms");
  }
  return `Mainセッションで完了した単一のbuilt-inツールのうち、結果のunix_msが${time.unixMs}のものについて、ツールの正確な名前と結果内のlocal、utc、timezoneを確認してください。回答は必ず「Side Chat確認完了：tool=<tool名> / local=<local> / utc=<utc> / timezone=<timezone> です。」という日本語の1文だけにしてください。Mainセッションの履歴だけを根拠にし、ツールは使わないでください。`;
}

export function providerConnectionLiveSideChatAnswerAccepted(answer, time) {
  return typeof answer === "string"
    && typeof time?.local === "string"
    && time.local.length > 0
    && typeof time?.utc === "string"
    && time.utc.length > 0
    && typeof time?.timezone === "string"
    && time.timezone.length > 0
    && answer.trim() === `Side Chat確認完了：tool=current_time / local=${time.local} / utc=${time.utc} / timezone=${time.timezone} です。`;
}

export function providerConnectionLiveSideChatMainPreserved(baseline, configuredSurface, sideChat) {
  return case52Stage5MainMatches(configuredSurface, baseline)
    && sameValue(sideChat?.mainBaseline, baseline)
    && case52Stage5MainMatches(sideChat?.completedSurface, baseline);
}

const SHOW_SETTINGS = Object.freeze({
  selector: 'aside.sidebar button.settings[data-action="show-config"][title="設定"]',
  identity: { tag: "BUTTON", action: "show-config" },
});
const BASE_URL = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] input.settings-control[data-config-key="model.base_url"]',
  identity: { tag: "INPUT", configKey: "model.base_url" },
});
const PROFILE_SELECT = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] select.settings-control[data-config-key="model.provider_profile"]',
  identity: { tag: "SELECT", configKey: "model.provider_profile" },
});
const MODEL_DETAILS = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] details[data-details-key="main-provider-manual-model"] > summary',
  identity: { tag: "DETAILS", detailsKey: "main-provider-manual-model" },
});
const MODEL_MANUAL = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] input#main-provider-model-manual[data-config-key="model.model"]',
  identity: { tag: "INPUT", id: "main-provider-model-manual", configKey: "model.model" },
});
const API_KEY_ENV = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] input.settings-control[data-config-key="model.api_key_env"]',
  identity: { tag: "INPUT", configKey: "model.api_key_env" },
});
const SIDE_SETTINGS_NAV = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-side-chat"]',
  identity: { tag: "A", href: "#settings-side-chat" },
});
const LOAD_SIDE_MODELS = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] section#settings-side-chat button[data-action="load-side-chat-models"]',
  identity: { tag: "BUTTON", action: "load-side-chat-models" },
});
const SAVE_GLOBAL_CONFIG = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] button[data-action="save-global-config"]',
  identity: { tag: "BUTTON", action: "save-global-config" },
});
const CLOSE_SETTINGS = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] button[data-action="close-overlay"]',
  identity: { tag: "BUTTON", action: "close-overlay" },
});
const PROMPT = Object.freeze({
  selector: "section.composer textarea#prompt",
  identity: { tag: "TEXTAREA", id: "prompt" },
});
const SEND = Object.freeze({
  selector: 'section.composer button[data-action="send"]',
  identity: { tag: "BUTTON", action: "send" },
});

function sameValue(left, right) {
  return JSON.stringify(left) === JSON.stringify(right);
}

function productFailure(code, message, evidence) {
  return new DesktopE2eError("product", code, message, evidence);
}

function errorObservation(error) {
  return {
    name: error?.name ?? "Error",
    code: error?.code ?? null,
    message: error?.message ?? String(error),
    evidence: error?.evidence ?? null,
  };
}

function canonicalProviderBaseUrl(value) {
  if (typeof value !== "string" || value.trim().length === 0) {
    throw new TypeError("manual.provider-openai-compatible provider_base_url must be a non-empty string");
  }
  let url;
  try { url = new URL(value.trim()); }
  catch (error) { throw new TypeError(`manual.provider-openai-compatible provider_base_url is invalid: ${error.message}`); }
  if (!new Set(["http:", "https:"]).has(url.protocol)
    || url.username.length > 0
    || url.password.length > 0
    || url.search.length > 0
    || url.hash.length > 0) {
    throw new TypeError("manual.provider-openai-compatible provider_base_url must be one credential-free HTTP(S) endpoint without query or fragment");
  }
  return url.toString().replace(/\/$/, "");
}

function canonicalModel(value) {
  if (typeof value !== "string") {
    throw new TypeError("manual.provider-openai-compatible model must be a string");
  }
  const normalized = value.trim();
  if (normalized.length === 0
    || Buffer.byteLength(normalized, "utf8") > 1024
    || /[\u0000-\u001f\u007f]/u.test(normalized)) {
    throw new TypeError("manual.provider-openai-compatible model must be a non-empty bounded model ID without control characters");
  }
  return normalized;
}

function canonicalApiKeyEnv(value, field) {
  if (value === undefined) return EMPTY_API_KEY_ENV;
  if (typeof value !== "string") {
    throw new TypeError(`manual.provider-openai-compatible ${field} must be an environment variable name or empty string`);
  }
  const normalized = value.trim();
  if (normalized !== "" && !/^[A-Za-z0-9_]+$/u.test(normalized)) {
    throw new TypeError(`manual.provider-openai-compatible ${field} must be an environment variable name or empty string`);
  }
  return normalized;
}

export function normalizeProviderConnectionLiveOptions(options, { extendedConnection = true } = {}) {
  if (options === null || typeof options !== "object" || Array.isArray(options)) {
    throw new TypeError("manual.provider-openai-compatible requires one scenario config object");
  }
  const allowed = new Set([
    "provider_base_url", "model", "side_chat_after_completion",
    ...(extendedConnection ? ["api_key_env", "side_model", "side_api_key_env"] : []),
  ]);
  const unknown = Object.keys(options).filter((key) => !allowed.has(key));
  if (unknown.length > 0) {
    throw new TypeError(`unknown manual.provider-openai-compatible option: ${unknown.join(",")}`);
  }
  const sideChatAfterCompletion = options.side_chat_after_completion ?? false;
  if (typeof sideChatAfterCompletion !== "boolean") {
    throw new TypeError("manual.provider-openai-compatible side_chat_after_completion must be a boolean");
  }
  const apiKeyEnv = canonicalApiKeyEnv(options.api_key_env, "api_key_env");
  const sideApiKeyEnv = canonicalApiKeyEnv(options.side_api_key_env, "side_api_key_env");
  return Object.freeze({
    providerBaseUrl: canonicalProviderBaseUrl(options.provider_base_url),
    model: canonicalModel(options.model),
    sideChatAfterCompletion,
    ...(apiKeyEnv === "" ? {} : { apiKeyEnv }),
    ...(options.side_model === undefined ? {} : { sideModel: canonicalModel(options.side_model) }),
    ...(sideApiKeyEnv === "" ? {} : { sideApiKeyEnv }),
  });
}

export function providerConnectionLiveFixtureConfig() {
  return `[model]
base_url = ${JSON.stringify(BASELINE_BASE_URL)}
model = ${JSON.stringify(BASELINE_MODEL)}
provider_profile = ${JSON.stringify(BASELINE_PROFILE)}
api_key_env = ${JSON.stringify(BASELINE_API_KEY_ENV)}
connect_timeout_ms = 10000
request_timeout_ms = 180000
context_window = 32768
supports_tools = true
supports_images = false
parallel_tool_calls = false

[permissions]
access_mode = "auto_review"

[multi_agent]
enabled = false
mode = "explicit_request_only"
max_concurrent_agents = 2
max_concurrent_model_requests = 1

[docling]
enabled = false

[mcp]
enabled = false
`;
}

function desiredConnection(options) {
  return {
    baseUrl: options.providerBaseUrl,
    model: options.model,
    providerProfile: PROFILE,
    apiKeyEnv: options.apiKeyEnv ?? EMPTY_API_KEY_ENV,
  };
}

export function providerConnectionLiveSideOptions(options) {
  return {
    providerProfile: PROFILE,
    providerBaseUrl: options.providerBaseUrl,
    sideModel: options.sideModel ?? options.model,
    sideApiKeyEnv: options.sideApiKeyEnv ?? EMPTY_API_KEY_ENV,
  };
}

export function providerConnectionLiveSideCatalogRequired(options) {
  return options.sideChatAfterCompletion === true
    && (options.sideModel !== undefined || options.sideApiKeyEnv !== undefined);
}

export function expectedProviderConnectionSideCatalogLoad(surface, options) {
  const target = surface?.projection?.config_target;
  if (typeof target?.configGeneration !== "string" || target.configGeneration.length === 0) {
    throw new TypeError("provider Side catalog load requires one config generation");
  }
  const side = providerConnectionLiveSideOptions(options);
  const catalogUrl = new URL(side.providerBaseUrl);
  const pathname = catalogUrl.pathname.replace(/\/+$/, "");
  catalogUrl.pathname = pathname.endsWith("/v1") ? pathname.slice(0, -3) || "/" : pathname || "/";
  return {
    command: "load_side_chat_models",
    args: {
      baseUrl: catalogUrl.toString().replace(/\/+$/, ""),
      providerProfile: side.providerProfile,
      apiKeyEnv: side.sideApiKeyEnv,
      expectedConfigGeneration: target.configGeneration,
    },
  };
}

export function providerConnectionLiveSideBinding(side) {
  return {
    owner_session_id: side?.owner_session_id ?? null,
    chat_id: side?.chat_id ?? null,
    provider_profile: side?.provider_profile ?? null,
    base_url: side?.base_url ?? null,
    model: side?.model ?? null,
    api_key_env: side?.api_key_env ?? "",
    context_scope: side?.context_scope ?? null,
    generation: side?.generation ?? null,
    draft_revision: side?.draft_revision ?? null,
    context_as_of_append_position: side?.context_as_of_append_position ?? null,
  };
}

export function providerConnectionLiveSideReopenReady(surface, options, { main, binding }) {
  const projection = surface?.projection;
  const currentMain = case52Stage5MainSnapshot(surface);
  const side = projection?.side_chat;
  const desired = providerConnectionLiveSideOptions(options);
  const mainKeys = ["session_id", "selected_session_id", "main_draft", "active_turn_id", "admission_revision", "latest_turn_id", "turn_page_total", "turn_page_limit"];
  return case52Stage5MainMatches(surface, currentMain)
    && surfaceHasNoErrors(surface)
    && mainKeys.every((key) => currentMain[key] === main[key])
    && finalAssistant(projection) === (main.primary_rows?.filter((row) => row.kind === "assistant").at(-1)?.body.trim() ?? "")
    && case52RestartContinuityFailures({
      beforeSessionId: main.session_id, afterSessionId: currentMain.session_id,
      beforeHistory: main.canonical_rows, afterHistory: currentMain.canonical_rows,
    }).length === 0
    && typeof binding?.chat_id === "string" && binding.chat_id.length > 0
    && sameValue(providerConnectionLiveSideBinding(side), binding)
    && side.configured === true && side.deleting === false
    && side.owner_session_id === main.session_id
    && side.provider_profile === desired.providerProfile && side.base_url === desired.providerBaseUrl
    && side.model === desired.sideModel && (side.api_key_env ?? "") === desired.sideApiKeyEnv
    && side.context_scope === "owner_session"
    && side.status === "idle" && side.last_error === "" && side.can_send === true && side.can_cancel === false
    && side.draft_text === "" && side.draft_quote === null
    && Array.isArray(side.messages) && side.messages.length === 0;
}

function fieldValue(projection, key) {
  const rows = Array.isArray(projection?.config_fields) ? projection.config_fields : [];
  const matches = rows.filter((row) => row?.key === key);
  return matches.length === 1 ? matches[0].value : null;
}

export function expectedProviderConnectionGlobalSave(surface, options) {
  const projection = surface?.projection;
  if (!projection?.config_target) throw new TypeError("provider connection save expectation requires a config target");
  const desired = desiredConnection(options);
  return {
    command: "save_global_config",
    args: {
      values: expectedConfigCommandValues(projection, {
        "model.base_url": desired.baseUrl,
        "model.model": desired.model,
        "model.provider_profile": desired.providerProfile,
        "model.api_key_env": desired.apiKeyEnv,
      }, { editedKeys: desired.apiKeyEnv ? ["model.api_key_env"] : [] }),
      expectedTarget: structuredClone(projection.config_target),
    },
  };
}

export async function observeProviderConnectionLiveSurface(cdp) {
  return cdp.evaluate(`(async () => {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    if (typeof invoke !== 'function') throw new Error('tauri-invoke-unavailable');
    const projection = await invoke('desktop_state');
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    const visible = (element) => {
      if (!(element instanceof HTMLElement) || !element.isConnected) return false;
      const style = getComputedStyle(element);
      const rect = element.getBoundingClientRect();
      return style.display !== 'none' && style.visibility !== 'hidden' && Number(style.opacity) !== 0
        && rect.width > 0 && rect.height > 0;
    };
    const matches = (selector) => Array.from(document.querySelectorAll(selector));
    const one = (selector) => {
      const rows = matches(selector);
      const node = rows.length === 1 ? rows[0] : null;
      return { count: rows.length, node, visible: visible(node) };
    };
    const control = (selector) => {
      const found = one(selector);
      const node = found.node;
      return {
        count: found.count,
        visible: found.visible,
        enabled: (node instanceof HTMLInputElement || node instanceof HTMLSelectElement || node instanceof HTMLTextAreaElement)
          && !node.disabled && !node.readOnly,
        value: node instanceof HTMLInputElement || node instanceof HTMLSelectElement || node instanceof HTMLTextAreaElement
          ? node.value
          : null,
        options: node instanceof HTMLSelectElement ? Array.from(node.options).map((option) => option.value) : [],
      };
    };
    const button = (selector) => {
      const found = one(selector);
      return {
        count: found.count,
        visible: found.visible,
        enabled: found.node instanceof HTMLButtonElement
          && !found.node.disabled
          && found.node.getAttribute('aria-disabled') !== 'true',
      };
    };
    const text = (selector) => {
      const found = one(selector);
      return {
        count: found.count,
        visible: found.visible,
        text: found.node instanceof HTMLElement ? found.node.innerText.trim() : null,
      };
    };
    const transcriptRows = (selector) => matches(selector).map((row) => ({
      text: (row.querySelector('.markdown-body')?.innerText ?? '').trim(),
      visible: visible(row),
    }));
    const completedSummaries = matches('main.conversation #thread article.message.work-summary.work_summary_completed').map((row) => {
      const summary = row.querySelector('details > summary');
      const body = row.querySelector('.work-summary-body');
      return {
        title: summary instanceof HTMLElement ? summary.innerText.trim() : null,
        body: body instanceof HTMLElement ? (body.textContent ?? '').trim() : null,
        visible: visible(row),
        summary_visible: visible(summary),
      };
    });
    const details = one('[role="dialog"][aria-labelledby="config-dialog-title"] details[data-details-key="main-provider-manual-model"]');
    const assistants = transcriptRows('main.conversation #thread article.message.assistant');
    return {
      projection,
      settings: {
        dialog: (() => {
          const found = one('[role="dialog"][aria-labelledby="config-dialog-title"]');
          return { count: found.count, visible: found.visible };
        })(),
        base_url: control(${JSON.stringify(BASE_URL.selector)}),
        profile: control(${JSON.stringify(PROFILE_SELECT.selector)}),
        model_details: { count: details.count, visible: details.visible, open: details.node instanceof HTMLDetailsElement && details.node.open },
        model: control(${JSON.stringify(MODEL_MANUAL.selector)}),
        api_key_env: control(${JSON.stringify(API_KEY_ENV.selector)}),
        dirty: matches('[role="dialog"][aria-labelledby="config-dialog-title"] .dirty-badge.visible').filter(visible).length === 1,
        save: button(${JSON.stringify(SAVE_GLOBAL_CONFIG.selector)}),
        close: button(${JSON.stringify(CLOSE_SETTINGS.selector)}),
      },
      side_catalog: {
        section: (() => {
          const found = one('[role="dialog"][aria-labelledby="config-dialog-title"] section#settings-side-chat');
          return { count: found.count, visible: found.visible, busy: found.node?.getAttribute('aria-busy') ?? null };
        })(),
        base_url: control('input#side-chat-base-url[data-config-key="side_chat.base_url"]'),
        profile: control('select#side-chat-provider-profile[data-config-key="side_chat.provider_profile"]'),
        api_key_env: control('input#side-chat-api-key-env[data-config-key="side_chat.api_key_env"]'),
        model: control('select#side-chat-model[data-config-key="side_chat.model"]'),
        model_options: matches('select#side-chat-model[data-config-key="side_chat.model"] option').map((option) => ({
          id: option.value, label: (option.textContent ?? '').trim(), disabled: option.disabled,
        })),
        load: button(${JSON.stringify(LOAD_SIDE_MODELS.selector)}),
        status: (() => {
          const found = one('#side-chat-model-catalog-status');
          return { count: found.count, visible: found.visible, text: found.node?.textContent?.trim() ?? null, error: found.node?.classList.contains('error') ?? false };
        })(),
      },
      prompt: control(${JSON.stringify(PROMPT.selector)}),
      send: button(${JSON.stringify(SEND.selector)}),
      assistants,
      completed_summaries: completedSummaries,
      terminal_dom: {
        topbar_title: text('header.topbar h1'),
        topbar_status: text('header.topbar .status-line > span'),
        visible_run_strip_count: matches('section.run-strip').filter(visible).length,
        visible_task_activity_indicator_count: matches('.task-activity-indicator').filter(visible).length,
        visible_selected_activity_row_count: matches('aside.sidebar .nav-row-wrap.selected[data-task-activity-row]').filter(visible).length,
      },
      visible_fatal_count: matches('.fatal').filter(visible).length,
      visible_recoverable_error_count: matches('.ui-error-notice').filter(visible).length,
      visible_validation_error_count: matches('.validation.error').filter(visible).length,
      visible_transcript_error_count: matches('main.conversation #thread article.message.error').filter(visible).length,
    };
  })()`);
}

function surfaceErrorFree(surface) {
  return surface?.visible_fatal_count === 0
    && surface?.visible_recoverable_error_count === 0
    && surface?.visible_validation_error_count === 0
    && surface?.visible_transcript_error_count === 0;
}

function exactSideCatalogControls(surface, options) {
  const side = providerConnectionLiveSideOptions(options);
  const catalog = surface?.side_catalog;
  return surface?.projection?.overlay === "config"
    && surfaceErrorFree(surface)
    && surface.settings?.dialog?.visible === true
    && surface.settings.dirty === false
    && catalog?.section?.count === 1 && catalog.section.visible === true
    && catalog.base_url?.value === side.providerBaseUrl
    && catalog.profile?.value === side.providerProfile
    && catalog.api_key_env?.value === side.sideApiKeyEnv
    && catalog.model?.value === side.sideModel
    && fieldValue(surface.projection, "side_chat.base_url") === side.providerBaseUrl
    && fieldValue(surface.projection, "side_chat.provider_profile") === side.providerProfile
    && fieldValue(surface.projection, "side_chat.model") === side.sideModel
    && fieldValue(surface.projection, "side_chat.api_key_env") === side.sideApiKeyEnv;
}

export function providerConnectionLiveSideCatalogReady(surface, options, configTarget) {
  if (!exactSideCatalogControls(surface, options)
    || !sameValue(surface.projection.config_target, configTarget)) return false;
  const catalog = surface.side_catalog;
  const side = providerConnectionLiveSideOptions(options);
  const matches = Array.isArray(catalog.model_options)
    ? catalog.model_options.filter((option) => option?.id === side.sideModel)
    : [];
  return catalog.section.busy === "false"
    && catalog.load?.count === 1 && catalog.load.visible === true && catalog.load.enabled === true
    && catalog.status?.count === 1 && catalog.status.visible === true && catalog.status.error === false
    && /^[1-9][0-9]*件のモデルから選択できます。$/u.test(catalog.status.text ?? "")
    && matches.length === 1 && matches[0].disabled === false
    && typeof matches[0].label === "string" && !matches[0].label.endsWith("（現在の設定）");
}

function exactSettingsControls(surface, expected, { dirty, detailsOpen = true }) {
  return surface?.projection?.overlay === "config"
    && surface?.settings?.dialog?.count === 1
    && surface.settings.dialog.visible === true
    && surface.settings.base_url.count === 1
    && surface.settings.base_url.visible === true
    && surface.settings.base_url.enabled === true
    && surface.settings.base_url.value === expected.baseUrl
    && surface.settings.profile.count === 1
    && surface.settings.profile.visible === true
    && surface.settings.profile.enabled === true
    && surface.settings.profile.value === expected.providerProfile
    && surface.settings.profile.options.includes(PROFILE)
    && surface.settings.model_details.count === 1
    && surface.settings.model_details.open === detailsOpen
    && surface.settings.model.count === 1
    && (!detailsOpen || surface.settings.model.visible === true)
    && surface.settings.model.enabled === true
    && surface.settings.model.value === expected.model
    && surface.settings.api_key_env.count === 1
    && surface.settings.api_key_env.visible === true
    && surface.settings.api_key_env.enabled === true
    && surface.settings.api_key_env.value === expected.apiKeyEnv
    && surface.settings.dirty === dirty
    && surface.settings.save.count === 1
    && surface.settings.save.visible === true
    && surface.settings.save.enabled === dirty
    && surface.settings.close.count === 1
    && surface.settings.close.visible === true
    && surfaceErrorFree(surface);
}

function persistedConnectionReady(surface, desired) {
  return fieldValue(surface?.projection, "model.base_url") === desired.baseUrl
    && fieldValue(surface?.projection, "model.model") === desired.model
    && fieldValue(surface?.projection, "model.provider_profile") === desired.providerProfile
    && fieldValue(surface?.projection, "model.api_key_env") === desired.apiKeyEnv
    && fieldValue(surface?.projection, "model.supports_tools") === "true"
    && surface?.projection?.provider_effective_base_url === desired.baseUrl
    && surface?.projection?.provider_effective_model_id === desired.model
    && surface?.projection?.provider_effective_profile === desired.providerProfile
    && surface?.projection?.provider_effective_api_key_env === desired.apiKeyEnv;
}

export function restoredProviderConnectionReady(surface, options) {
  const desired = desiredConnection(options);
  return exactSettingsControls(surface, desired, { dirty: false })
    && persistedConnectionReady(surface, desired);
}

export function savedProviderConnectionReady(surface, options, baselineTarget) {
  const desired = desiredConnection(options);
  return exactSettingsControls(surface, desired, { dirty: false, detailsOpen: false })
    && persistedConnectionReady(surface, desired)
    && advancedConfigTarget(surface?.projection?.config_target, baselineTarget);
}

export function parseCurrentTimeWorkSummary(value) {
  if (typeof value !== "string") return null;
  const terminalRows = Array.from(value.matchAll(/^- \[(完了|失敗|拒否|キャンセル)\] ([^\r\n]+)$/gmu));
  if (terminalRows.length !== 1
    || terminalRows[0][1] !== "完了"
    || terminalRows[0][2] !== "Current time") return null;
  const matches = Array.from(value.matchAll(
    /^- \[完了\] Current time\r?\n {2}出力: local: ([^ ]+) utc: ([^ ]+) timezone: ([^ ]+) unix_ms: ([0-9]+)$/gmu,
  ));
  if (matches.length !== 1) return null;
  return {
    local: matches[0][1],
    utc: matches[0][2],
    timezone: matches[0][3],
    unixMs: matches[0][4],
  };
}

function finalAssistant(projection) {
  const rows = Array.isArray(projection?.transcript_rows) ? projection.transcript_rows : [];
  return rows.filter((row) => row?.row_kind === "assistant" && typeof row.body === "string").at(-1)?.body.trim() ?? "";
}

export function providerConnectionLiveControlTokenLeaks(projection) {
  const rows = Array.isArray(projection?.transcript_rows) ? projection.transcript_rows : [];
  return rows.flatMap((row, rowIndex) => {
    if (row?.row_kind !== "assistant" || typeof row.body !== "string") return [];
    const markers = OPENAI_CHAT_TEMPLATE_CONTROL_TOKENS.filter((marker) => row.body.includes(marker));
    return markers.length === 0 ? [] : [{ row_index: rowIndex, markers }];
  });
}

function completedWorkSummaries(projection) {
  const rows = Array.isArray(projection?.transcript_rows) ? projection.transcript_rows : [];
  return rows.filter((row) => row?.row_kind === "work_summary_completed");
}

function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&");
}

export function currentTimeFromCompletedProjection(projection) {
  const summaries = completedWorkSummaries(projection);
  return summaries.length === 1
    ? parseCurrentTimeWorkSummary(summaries[0].body)
    : null;
}

function assistantUsesTime(assistant, time) {
  const expected = `接続確認完了：local=${time.local} / utc=${time.utc} / timezone=${time.timezone} です。`;
  return assistant === expected;
}

function completedSummaryDomUsesTime(summary, time) {
  if (typeof summary?.body !== "string") return false;
  const renderedTime = new RegExp(
    `local:\\s*${escapeRegExp(time.local)}\\s+utc:\\s*${escapeRegExp(time.utc)}\\s+timezone:\\s*${escapeRegExp(time.timezone)}\\s+unix_ms:\\s*${escapeRegExp(time.unixMs)}(?:$|\\s)`,
    "u",
  );
  return renderedTime.test(summary.body);
}

function terminalToolProjectionUsesTime(projection, time) {
  const expectedToolStatus = `ツール: 1件中1件を表示（要確認を優先・新しい順）\n- [完了] Current time: local: ${time.local} utc: ${time.utc} timezone: ${time.timezone} unix_ms: ${time.unixMs}`;
  return projection?.tool_status_text === expectedToolStatus
    && projection?.latest_tool_summary === "完了: 時刻の確認"
    && typeof projection?.progress_text === "string"
    && projection.progress_text.includes(
      "ツール: 1件開始 / 1件完了 / 0件拒否 / 0件キャンセル / 0件失敗",
    );
}

function idleHubPollingAllowed(projection, options) {
  return options?.allowIdleHubPolling === true && projection?.async_polling_required === true
    && projection?.hub?.status === "connected"
    && projection.hub.active_main === null && projection.hub.active_side_chat === null;
}

function liveCurrentTimeProjectionAccepted(surface, options) {
  const projection = surface?.projection;
  const summaries = completedWorkSummaries(projection);
  const time = currentTimeFromCompletedProjection(projection);
  if (time === null
    || !surfaceErrorFree(surface)
    || providerConnectionLiveControlTokenLeaks(projection).length > 0) return false;
  const assistant = finalAssistant(projection);
  return projection?.run_status_key === "completed"
    && (options?.providerBaseUrl === undefined || persistedConnectionReady(surface, desiredConnection(options)))
    && projection?.task_activity_state === "idle"
    && projection?.busy === false
    && projection?.agent_tree_active === false
    && projection?.post_run_refresh_pending === false
    && projection?.background_mutation_pending === false
    && (projection?.async_polling_required === false || idleHubPollingAllowed(projection, options))
    && Array.isArray(projection?.pending_async_operations)
    && projection.pending_async_operations.length === 0
    && projection?.overlay === "none"
    && projection?.confirmation_visible === false
    && projection?.confirmation_id === null
    && projection?.confirmation == null
    && projection?.draft_prompt === ""
    && projection?.can_submit === true
    && /\[完了\]/u.test(projection?.session_rows?.[projection?.selected_session_index]?.label ?? "")
    && projection?.status_message === "実行完了"
    && summaries.length === 1
    && terminalToolProjectionUsesTime(projection, time)
    && assistantUsesTime(assistant, time);
}

function liveCurrentTimeDomAccepted(surface, time) {
  const projection = surface?.projection;
  const visibleAssistants = Array.isArray(surface?.assistants)
    ? surface.assistants.filter((row) => row?.visible === true)
    : [];
  const visibleAssistant = visibleAssistants.length === 1
    && assistantUsesTime(visibleAssistants[0].text, time);
  const completedSummary = surface?.completed_summaries?.length === 1
    ? surface.completed_summaries[0]
    : null;
  const canonicalSummary = completedWorkSummaries(projection)[0];
  return visibleAssistant
    && completedSummary?.visible === true
    && completedSummary.summary_visible === true
    && completedSummary.title === canonicalSummary?.title
    && completedSummaryDomUsesTime(completedSummary, time)
    && surface?.terminal_dom?.topbar_title?.count === 1
    && surface.terminal_dom.topbar_title.visible === true
    && surface.terminal_dom.topbar_title.text === projection?.selected_session_title
    && !/\[(完了|実行中)\]/u.test(surface.terminal_dom.topbar_title.text)
    && surface.terminal_dom.topbar_status?.count === 1
    && surface.terminal_dom.topbar_status.visible === true
    && surface.terminal_dom.topbar_status.text === projection?.status_message
    && surface.terminal_dom.topbar_status.text === "実行完了"
    && surface.terminal_dom.visible_run_strip_count === 0
    && surface.terminal_dom.visible_task_activity_indicator_count === 0
    && surface.terminal_dom.visible_selected_activity_row_count === 0;
}

export function liveCurrentTimeTerminalAccepted(surface, options = {}) {
  if (!liveCurrentTimeProjectionAccepted(surface, options)) return false;
  const time = currentTimeFromCompletedProjection(surface.projection);
  return liveCurrentTimeDomAccepted(surface, time);
}

export function liveCurrentTimeTerminalDecision(surface, options = {}) {
  if (surface && !surfaceErrorFree(surface)) return "fail";
  const projection = surface?.projection;
  const status = projection?.run_status_key;
  if (status === "failed" || status === "cancelled") return "fail";
  if (status === "completed") {
    const refreshPending = projection?.post_run_refresh_pending === true
      || projection?.background_mutation_pending === true
      || (projection?.async_polling_required === true && !idleHubPollingAllowed(projection, options))
      || (Array.isArray(projection?.pending_async_operations)
        && projection.pending_async_operations.length > 0);
    if (refreshPending) return "pending";
    if (!liveCurrentTimeProjectionAccepted(surface, options)) return "fail";
    return liveCurrentTimeTerminalAccepted(surface, options) ? "pass" : "pending";
  }
  return "pending";
}

function classifyObservationFailure(error, code, message) {
  if (error?.code === "observation-timeout" && error?.evidence?.last_error === null) {
    return productFailure(code, message, error.evidence);
  }
  return error;
}

async function waitForProductStage({ label, timeoutMs = 30_000, sample, decide, code, message }) {
  let terminal = "pending";
  let observed;
  try {
    observed = await waitForObservation({
      label,
      timeoutMs,
      pollMs: 100,
      retrySampleErrors: false,
      sample,
      accept: (value) => {
        terminal = decide(value);
        return terminal !== "pending";
      },
    });
  } catch (error) {
    throw classifyObservationFailure(error, code, message);
  }
  if (terminal === "fail") throw productFailure(code, message, observed.value);
  return observed;
}

function trustedClickEvents(locator) {
  return [
    { type: "pointerdown", identity: locator.identity, button: 0, buttons: 1 },
    { type: "pointerup", identity: locator.identity, button: 0, buttons: 0 },
    { type: "click", identity: locator.identity, button: 0, buttons: 0 },
  ];
}

async function trustedClick(input, locator) {
  const start = (await input.snapshotProbe()).sequence;
  const target = await input.click(locator);
  const snapshot = await input.snapshotProbe(start);
  const probe = assertTrustedProbeSequence(snapshot, {
    afterSequence: start,
    expected: trustedClickEvents(locator),
  });
  return { target, probe, sequence: snapshot.sequence };
}

async function exactDomValue(cdp, selector) {
  return cdp.evaluate(`(() => {
    const rows = document.querySelectorAll(${JSON.stringify(selector)});
    const node = rows.length === 1 ? rows[0] : null;
    return {
      count: rows.length,
      value: node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement || node instanceof HTMLSelectElement
        ? node.value
        : null,
    };
  })()`);
}

async function waitForDomValue(cdp, locator, expected) {
  return waitForObservation({
    label: `exact DOM value ${locator.identity.configKey ?? locator.identity.id ?? "control"}`,
    timeoutMs: 10_000,
    pollMs: 50,
    retrySampleErrors: false,
    sample: () => exactDomValue(cdp, locator.selector),
    accept: (value) => value.count === 1 && value.value === expected,
  });
}

async function trustedReplaceText({ cdp, input, locator, text }) {
  const initial = await exactDomValue(cdp, locator.selector);
  if (initial.count !== 1) throw new Error("trusted text replacement target cardinality drifted");
  if (initial.value === text) return { changed: false, initial };
  const click = await trustedClick(input, locator);
  const clearStart = click.sequence;
  await input.keyDown("Control");
  try { await input.pressKey("a"); }
  finally { await input.keyUp("Control"); }
  await input.pressKey("Backspace");
  const cleared = await input.snapshotProbe(clearStart);
  const clearProbe = assertTrustedProbeSequence(cleared, {
    afterSequence: clearStart,
    expected: [
      { type: "keydown", identity: locator.identity, key: "Control", code: "ControlLeft" },
      { type: "keydown", identity: locator.identity, key: "a", code: "KeyA" },
      { type: "keyup", identity: locator.identity, key: "a", code: "KeyA" },
      { type: "keyup", identity: locator.identity, key: "Control", code: "ControlLeft" },
      { type: "keydown", identity: locator.identity, key: "Backspace", code: "Backspace" },
      { type: "keyup", identity: locator.identity, key: "Backspace", code: "Backspace" },
    ],
  });
  let insertion = null;
  if (text.length > 0) {
    const insertStart = cleared.sequence;
    const inserted = await input.insertText(locator, text);
    const snapshot = await input.snapshotProbe(insertStart);
    insertion = {
      inserted,
      probe: assertTrustedTextInsertion(snapshot, {
        afterSequence: insertStart,
        identity: locator.identity,
        text,
      }),
    };
  }
  const final = await waitForDomValue(cdp, locator, text);
  return { changed: true, initial, click, clear_probe: clearProbe, insertion, final: final.value };
}

export function assertTrustedProviderProfileSelection(snapshot, afterSequence) {
  return assertTrustedProbeSequence(snapshot, {
    afterSequence,
    expected: [
      { type: "change", identity: PROFILE_SELECT.identity },
    ],
  });
}

async function trustedSelectOpenAiCompatible({ cdp, input }) {
  const initial = await exactDomValue(cdp, PROFILE_SELECT.selector);
  if (initial.count !== 1) throw new Error("provider profile target cardinality drifted");
  if (initial.value === PROFILE) return { changed: false, initial };
  const click = await trustedClick(input, PROFILE_SELECT);
  const start = click.sequence;
  await input.pressKey("o");
  await input.pressKey("Enter");
  const snapshot = await input.snapshotProbe(start);
  const probe = assertTrustedProviderProfileSelection(snapshot, start);
  const final = await waitForDomValue(cdp, PROFILE_SELECT, PROFILE);
  return { changed: true, initial, click, probe, final: final.value };
}

async function openModelDetails(cdp, input) {
  const before = await observeProviderConnectionLiveSurface(cdp);
  if (before.settings.model_details.open) return { changed: false };
  const click = await trustedClick(input, MODEL_DETAILS);
  const settled = await waitForProductStage({
    label: "manual provider model ID control",
    sample: () => observeProviderConnectionLiveSurface(cdp),
    decide: (surface) => !surfaceErrorFree(surface)
      ? "fail"
      : surface?.settings?.model_details?.open === true && surface?.settings?.model?.visible === true
        ? "pass"
        : "pending",
    code: "provider-live-model-control-not-visible",
    message: "Preferences did not expose the manual model ID control after trusted activation",
  });
  return { changed: true, click, surface: settled.value };
}

function baselineConnection() {
  return {
    baseUrl: BASELINE_BASE_URL,
    model: BASELINE_MODEL,
    providerProfile: BASELINE_PROFILE,
    apiKeyEnv: BASELINE_API_KEY_ENV,
  };
}

function sameConfigTargetOwner(current, baseline) {
  return current?.workspacePath === baseline?.workspacePath
    && current?.sessionId === baseline?.sessionId
    && typeof current?.configGeneration === "string"
    && current.configGeneration.length > 0;
}

function advancedConfigTarget(current, baseline) {
  return sameConfigTargetOwner(current, baseline)
    && current.configGeneration !== baseline.configGeneration;
}

function stableRestoredDecision(options, now = () => Date.now()) {
  let acceptedSince = null;
  return (surface) => {
    if (surface && !surfaceErrorFree(surface)) return "fail";
    if (!restoredProviderConnectionReady(surface, options)) {
      acceptedSince = null;
      return "pending";
    }
    const observedAt = now();
    if (acceptedSince === null) {
      acceptedSince = observedAt;
      return "pending";
    }
    return observedAt - acceptedSince >= SETTINGS_STABILITY_MS ? "pass" : "pending";
  };
}

async function waitForCommands(probe, afterSequence, expected) {
  const observed = await waitForObservation({
    label: "exact provider global save command",
    timeoutMs: 10_000,
    pollMs: 50,
    retrySampleErrors: false,
    sample: () => probe.snapshot(afterSequence),
    accept: (snapshot) => snapshot.calls.length >= expected.length,
  });
  return assertExactDesktopCommandSequence(observed.value, { afterSequence, expected });
}

async function reloadProviderSideCatalog({ cdp, input, sink, options, state, generation }) {
  const commandProbe = new DesktopCommandProbe(cdp, {
    probeId: "provider-live-side-catalog",
    commands: ["load_side_chat_models"],
  });
  let primaryError = null;
  try {
    await commandProbe.install();
    const open = await trustedClick(input, SHOW_SETTINGS);
    await waitForProductStage({
      label: "Side catalog Settings opened",
      sample: () => observeProviderConnectionLiveSurface(cdp),
      decide: (surface) => !surfaceErrorFree(surface) ? "fail"
        : surface.projection?.overlay === "config" ? "pass" : "pending",
      code: "provider-live-side-catalog-settings-open",
      message: "saved Side Settings did not open for the catalog reload",
    });
    const navigate = await trustedClick(input, SIDE_SETTINGS_NAV);
    const before = await waitForProductStage({
      label: "saved Side catalog controls ready",
      sample: () => observeProviderConnectionLiveSurface(cdp),
      decide: (surface) => !surfaceErrorFree(surface) ? "fail"
        : exactSideCatalogControls(surface, options)
          && surface.side_catalog.load?.enabled === true ? "pass" : "pending",
      code: "provider-live-side-catalog-config-mismatch",
      message: "Side catalog reload did not target the explicitly saved Side model and credential reference",
    });
    const configTarget = structuredClone(before.value.projection.config_target);
    const expected = expectedProviderConnectionSideCatalogLoad(before.value, options);
    const start = (await commandProbe.snapshot()).sequence;
    const load = await trustedClick(input, LOAD_SIDE_MODELS);
    const command = await waitForCommands(commandProbe, start, [expected]);
    const loaded = await waitForProductStage({
      label: "Side authenticated catalog settled with the selected model",
      timeoutMs: 60_000,
      sample: () => observeProviderConnectionLiveSurface(cdp),
      decide: (surface) => !surfaceErrorFree(surface) || surface.side_catalog?.status?.error === true ? "fail"
        : providerConnectionLiveSideCatalogReady(surface, options, configTarget) ? "pass" : "pending",
      code: "provider-live-side-catalog-mismatch",
      message: "Side catalog did not accept the exact credential target and expose the selected model",
    });
    const screenshot = await captureScenarioScreenshot({
      cdp, sink, name: "provider-openai-compatible-side-catalog-ready", owner: OWNER,
    });
    const evidence = {
      input_kind: "browser_trusted", open, navigate, load, command,
      identity_evidence: "exact-command-and-typed-settlement-dom",
      raw_catalog_response_captured: false,
      side_catalog: loaded.value.side_catalog,
      config_target: configTarget,
      screenshot,
    };
    await sink.record("provider-live-side-catalog-loaded", evidence, { phase: "executing", owner: OWNER });
    await trustedClick(input, CLOSE_SETTINGS);
    await waitForProductStage({
      label: "Side catalog Settings clean close",
      sample: () => observeProviderConnectionLiveSurface(cdp),
      decide: (surface) => !surfaceErrorFree(surface) ? "fail"
        : surface.projection?.overlay === "none" ? "pass" : "pending",
      code: "provider-live-side-catalog-settings-close",
      message: "Side catalog Settings did not close before the Side request",
    });
    return evidence;
  } catch (error) {
    primaryError = error;
    throw error;
  } finally {
    await settleGenerationResources(state, { commandProbe, generation, primaryError });
  }
}

async function settleGenerationResources(state, { input = null, commandProbe = null, generation, primaryError = null }) {
  const outcome = { generation, input: null, command_probe: null, failures: [] };
  if (input !== null) {
    try { outcome.input = await input.cleanup(); }
    catch (error) { outcome.failures.push({ owner: "webview-input", error: errorObservation(error) }); }
  }
  if (commandProbe !== null) {
    try { outcome.command_probe = await commandProbe.remove(); }
    catch (error) { outcome.failures.push({ owner: "desktop-command-probe", error: errorObservation(error) }); }
  }
  state.generationResources.push(outcome);
  if (outcome.failures.length > 0 && primaryError === null) {
    throw new DesktopE2eError(
      "harness",
      "provider-live-generation-resource-cleanup-failed",
      "live provider WebView input/command probes did not settle at the generation boundary",
      outcome,
    );
  }
  return outcome;
}

async function physicalFileIdentity(candidate) {
  const item = await lstat(candidate);
  if (!item.isFile() || item.isSymbolicLink()) {
    throw new Error(`workspace sentinel is not one physical file: ${candidate}`);
  }
  const bytes = await readFile(candidate);
  return {
    path: path.resolve(candidate),
    size_bytes: bytes.byteLength,
    sha256: crypto.createHash("sha256").update(bytes).digest("hex"),
  };
}

export function createProviderConnectionLiveScenario(rawOptions = {}) {
  const options = normalizeProviderConnectionLiveOptions(rawOptions);
  const state = {
    sentinelBaseline: null,
    generationResources: [],
    quiesceOutcome: null,
  };
  return Object.freeze({
    id: "manual.provider-openai-compatible",
    productOracle: "pass",
    manualGate: "not_required",
    databaseRequired: true,
    requestGracefulExit,
    async prepare({ context, sink, phase }) {
      await prepareDesktopFixture({
        context,
        sink,
        phase,
        owner: OWNER,
        configText: providerConnectionLiveFixtureConfig(),
        sentinelName: SENTINEL_NAME,
        sentinelText: "moyAI Desktop E2E OpenAI-compatible provider smoke fixture.\n",
      });
      state.sentinelBaseline = await physicalFileIdentity(path.join(context.paths.workspace, SENTINEL_NAME));
      await sink.record("provider-live-input", {
        provider_base_url: options.providerBaseUrl,
        model: options.model,
        provider_profile: PROFILE,
        api_key_env: options.apiKeyEnv ?? EMPTY_API_KEY_ENV,
        prompt: PROVIDER_OPENAI_COMPATIBLE_PROMPT,
        side_chat_after_completion: options.sideChatAfterCompletion,
        ...(options.sideChatAfterCompletion ? {
          side_model: options.sideModel ?? options.model,
          side_api_key_env: options.sideApiKeyEnv ?? EMPTY_API_KEY_ENV,
        } : {}),
        workspace_sentinel: state.sentinelBaseline,
        external_provider_owned_by_scenario: false,
      }, { phase, owner: OWNER });
    },
    async execute({ context, driver: firstCdp, host, sink }) {
      let firstInput = null;
      let firstCommands = null;
      let secondInput = null;
      let thirdInput = null;
      let firstSettled = false;
      let secondSettled = false;
      let thirdSettled = false;
      let primaryError = null;
      try {
        await acquireInteractiveShell({ context, driver: firstCdp, sink }, {
          evidenceOwner: OWNER,
          screenshotStem: "provider-live-shell-ready",
        });
        firstInput = new WebviewInput(firstCdp, { probeId: "provider-live-g1" });
        firstCommands = new DesktopCommandProbe(firstCdp, {
          probeId: "provider-live-g1",
          commands: ["save_global_config"],
        });
        await firstInput.installProbe();
        await firstCommands.install();

        await trustedClick(firstInput, SHOW_SETTINGS);
        await waitForProductStage({
          label: "baseline provider Preferences",
          sample: () => observeProviderConnectionLiveSurface(firstCdp),
          decide: (surface) => !surfaceErrorFree(surface)
            ? "fail"
            : surface?.projection?.overlay === "config"
              && surface?.settings?.base_url?.value === BASELINE_BASE_URL
              && surface?.settings?.profile?.value === BASELINE_PROFILE
              && surface?.settings?.api_key_env?.value === BASELINE_API_KEY_ENV
              && surface?.settings?.dirty === false
              ? "pass"
              : "pending",
          code: "provider-live-preferences-baseline-mismatch",
          message: "Preferences did not open with the isolated provider baseline",
        });
        await openModelDetails(firstCdp, firstInput);
        const editable = await waitForProductStage({
          label: "complete baseline provider Preferences controls",
          sample: () => observeProviderConnectionLiveSurface(firstCdp),
          decide: (surface) => !surfaceErrorFree(surface)
            ? "fail"
            : exactSettingsControls(surface, baselineConnection(), { dirty: false })
              ? "pass"
              : "pending",
          code: "provider-live-preferences-controls-mismatch",
          message: "Preferences did not expose the complete connection controls",
        });
        const saveTarget = structuredClone(editable.value.projection.config_target);

        const inputEvidence = {
          base_url: await trustedReplaceText({ cdp: firstCdp, input: firstInput, locator: BASE_URL, text: options.providerBaseUrl }),
          profile: await trustedSelectOpenAiCompatible({ cdp: firstCdp, input: firstInput }),
          model: await trustedReplaceText({ cdp: firstCdp, input: firstInput, locator: MODEL_MANUAL, text: options.model }),
          api_key_env: await trustedReplaceText({ cdp: firstCdp, input: firstInput, locator: API_KEY_ENV, text: options.apiKeyEnv ?? EMPTY_API_KEY_ENV }),
        };
        const desired = desiredConnection(options);
        const dirty = await waitForProductStage({
          label: "dirty OpenAI-compatible Preferences",
          sample: () => observeProviderConnectionLiveSurface(firstCdp),
          decide: (surface) => !surfaceErrorFree(surface)
            ? "fail"
            : exactSettingsControls(surface, desired, { dirty: true })
              ? "pass"
              : "pending",
          code: "provider-live-preferences-draft-mismatch",
          message: "trusted GUI input did not produce the exact OpenAI-compatible Preferences draft",
        });
        const dirtyScreenshot = await captureScenarioScreenshot({
          cdp: firstCdp,
          sink,
          name: "provider-openai-compatible-preferences-dirty",
          owner: OWNER,
        });
        const expectedSave = expectedProviderConnectionGlobalSave(dirty.value, options);
        const commandStart = (await firstCommands.snapshot()).sequence;
        await trustedClick(firstInput, SAVE_GLOBAL_CONFIG);
        const saved = await waitForProductStage({
          label: "saved OpenAI-compatible Preferences",
          timeoutMs: 60_000,
          sample: () => observeProviderConnectionLiveSurface(firstCdp),
          decide: (surface) => !surfaceErrorFree(surface)
            ? "fail"
            : savedProviderConnectionReady(surface, options, saveTarget)
              ? "pass"
              : "pending",
          code: "provider-live-global-save-mismatch",
          message: "Preferences did not atomically persist the OpenAI-compatible connection",
        });
        const saveCommand = await waitForCommands(firstCommands, commandStart, [expectedSave]);
        const savedScreenshot = await captureScenarioScreenshot({
          cdp: firstCdp,
          sink,
          name: "provider-openai-compatible-preferences-saved",
          owner: OWNER,
        });
        await sink.record("provider-live-preferences-saved", {
          input_kind: "browser_trusted",
          inputs: inputEvidence,
          dirty: dirty.value,
          saved: saved.value,
          save_command: saveCommand,
          screenshots: { dirty: dirtyScreenshot, saved: savedScreenshot },
        }, { phase: "executing", owner: OWNER });

        await trustedClick(firstInput, CLOSE_SETTINGS);
        await waitForProductStage({
          label: "clean Preferences close before restart",
          sample: () => observeProviderConnectionLiveSurface(firstCdp),
          decide: (surface) => !surfaceErrorFree(surface)
            ? "fail"
            : surface?.projection?.overlay === "none" ? "pass" : "pending",
          code: "provider-live-preferences-close-failed",
          message: "saved Preferences did not close cleanly",
        });
        firstSettled = true;
        await settleGenerationResources(state, {
          input: firstInput,
          commandProbe: firstCommands,
          generation: 1,
        });

        const restarted = await host.restart({ context, scenario: this, sink, driver: firstCdp, phase: "executing" });
        await acquireInteractiveShell({ context, driver: restarted.driver, sink }, {
          evidenceOwner: OWNER,
          screenshotStem: "provider-live-restarted-shell-ready",
        });
        secondInput = new WebviewInput(restarted.driver, { probeId: "provider-live-g2" });
        await secondInput.installProbe();
        await trustedClick(secondInput, SHOW_SETTINGS);
        await waitForProductStage({
          label: "restarted provider Preferences opened",
          sample: () => observeProviderConnectionLiveSurface(restarted.driver),
          decide: (surface) => !surfaceErrorFree(surface)
            ? "fail"
            : surface?.projection?.overlay === "config" ? "pass" : "pending",
          code: "provider-live-restart-preferences-open-failed",
          message: "Preferences did not open after the exact Desktop restart",
        });
        await openModelDetails(restarted.driver, secondInput);
        const restored = await waitForProductStage({
          label: "stable persisted OpenAI-compatible Preferences after restart",
          timeoutMs: 30_000,
          sample: () => observeProviderConnectionLiveSurface(restarted.driver),
          decide: stableRestoredDecision(options),
          code: "provider-live-restart-persistence-mismatch",
          message: "restart did not stably restore the saved OpenAI-compatible connection",
        });
        const restoredScreenshot = await captureScenarioScreenshot({
          cdp: restarted.driver,
          sink,
          name: "provider-openai-compatible-preferences-restored",
          owner: OWNER,
        });
        await sink.record("provider-live-preferences-restored", {
          restart: restarted.restart,
          stable_for_ms: SETTINGS_STABILITY_MS,
          surface: restored.value,
          screenshot: restoredScreenshot,
        }, { phase: "executing", owner: OWNER });

        await trustedClick(secondInput, CLOSE_SETTINGS);
        await waitForProductStage({
          label: "restored Preferences clean close",
          sample: () => observeProviderConnectionLiveSurface(restarted.driver),
          decide: (surface) => !surfaceErrorFree(surface)
            ? "fail"
            : surface?.projection?.overlay === "none"
              && surface?.prompt?.count === 1
              && surface.prompt.visible === true
              && surface.prompt.enabled === true
              ? "pass"
              : "pending",
          code: "provider-live-restored-preferences-close-failed",
          message: "restored Preferences did not return to the interactive composer",
        });
        const checkModes = await prepareManualModes({
          driver: restarted.driver, input: secondInput, sink, owner: OWNER, stem: "provider-live",
          options: { accessMode: "auto_review", formalVerification: false },
        });
        const promptInput = await trustedReplaceText({
          cdp: restarted.driver,
          input: secondInput,
          locator: PROMPT,
          text: PROVIDER_OPENAI_COMPATIBLE_PROMPT,
        });
        await waitForProductStage({
          label: "current_time prompt ready",
          sample: () => observeProviderConnectionLiveSurface(restarted.driver),
          decide: (surface) => !surfaceErrorFree(surface)
            ? "fail"
            : surface?.prompt?.value === PROVIDER_OPENAI_COMPATIBLE_PROMPT
              && surface?.send?.count === 1
              && surface.send.visible === true
              && surface.send.enabled === true
              ? "pass"
              : "pending",
          code: "provider-live-prompt-not-ready",
          message: "trusted GUI input did not produce a submit-ready current_time prompt",
        });
        await checkModes();
        const send = await trustedClick(secondInput, SEND);
        const terminal = await waitForProductStage({
          label: "OpenAI-compatible current_time terminal",
          timeoutMs: LIVE_TURN_TIMEOUT_MS,
          sample: () => observeProviderConnectionLiveSurface(restarted.driver),
          decide: (surface) => liveCurrentTimeTerminalDecision(surface, options),
          code: "provider-live-current-time-mismatch",
          message: "the OpenAI-compatible provider did not complete exactly one current_time tool round with a visible Japanese answer",
        });
        const time = currentTimeFromCompletedProjection(terminal.value.projection);
        const assistant = finalAssistant(terminal.value.projection);
        const terminalScreenshot = await captureScenarioScreenshot({
          cdp: restarted.driver,
          sink,
          name: "provider-openai-compatible-current-time-completed",
          owner: OWNER,
        });
        await sink.record("provider-live-current-time-completed", {
          input_kind: "browser_trusted",
          prompt_input: promptInput,
          send,
          provider_profile: terminal.value.projection.provider_effective_profile,
          provider_base_url: terminal.value.projection.provider_effective_base_url,
          model: terminal.value.projection.provider_effective_model_id,
          api_key_env: terminal.value.projection.provider_effective_api_key_env,
          current_time: time,
          assistant,
          surface: terminal.value,
          screenshot: terminalScreenshot,
        }, { phase: "executing", owner: OWNER });

        if (options.sideChatAfterCompletion) {
          const sessionId = terminal.value.projection?.draft_target?.sessionId;
          if (typeof sessionId !== "string" || sessionId.length === 0) {
            throw productFailure(
              "provider-live-side-chat-owner",
              "the completed current_time task has no selected session owner for Side Chat",
              { draft_target: terminal.value.projection?.draft_target ?? null },
            );
          }
          const sideOptions = providerConnectionLiveSideOptions(options);
          const mainBeforeSideSurface = await observeSideChatQuoteSurface(restarted.driver);
          const mainBeforeSideChat = case52Stage5MainSnapshot(mainBeforeSideSurface);
          if (!case52Stage5MainMatches(mainBeforeSideSurface, mainBeforeSideChat)) {
            throw productFailure(
              "provider-live-side-chat-main-baseline",
              "the completed current_time Main session was not stable before saving global Side Chat defaults",
              { main: mainBeforeSideChat },
            );
          }
          const sideSetup = await configureSideChat({
            cdp: restarted.driver,
            input: secondInput,
            sink,
            options: sideOptions,
            sessionId,
            evidenceName: "provider-openai-compatible-side-chat-configured",
          });
          const mainAfterConfigureSurface = await observeSideChatQuoteSurface(restarted.driver);
          if (!case52Stage5MainMatches(mainAfterConfigureSurface, mainBeforeSideChat)) {
            throw productFailure(
              "provider-live-side-chat-configure-main-drift",
              "global Side Chat save or ensure changed the completed current_time Main session",
              {
                expected: mainBeforeSideChat,
                observed: case52Stage5MainSnapshot(mainAfterConfigureSurface),
              },
            );
          }
          let sideCdp = restarted.driver;
          let sideInput = secondInput;
          let sideMainBaseline = mainBeforeSideChat;
          let sideReopen = null;
          if (providerConnectionLiveSideCatalogRequired(options)) {
            const expectedBinding = providerConnectionLiveSideBinding(mainAfterConfigureSurface.projection.side_chat);
            secondSettled = true;
            await settleGenerationResources(state, { input: secondInput, generation: 2 });
            const reopened = await host.restart({ context, scenario: this, sink, driver: sideCdp, phase: "executing" });
            sideCdp = reopened.driver;
            await acquireInteractiveShell({ context, driver: sideCdp, sink }, {
              evidenceOwner: OWNER, screenshotStem: "provider-live-side-reopened-shell-ready",
            });
            const restoredSide = await waitForProductStage({
              label: "cold reopened Side binding and Main owner",
              sample: () => observeSideChatQuoteSurface(sideCdp),
              decide: (surface) => !surfaceHasNoErrors(surface) ? "fail"
                : providerConnectionLiveSideReopenReady(surface, options, {
                  main: mainBeforeSideChat, binding: expectedBinding,
                }) ? "pass" : "pending",
              code: "provider-live-side-reopen-binding",
              message: "cold restart did not restore the same Side binding, credential reference, model, and completed Main owner",
            });
            sideMainBaseline = case52Stage5MainSnapshot(restoredSide.value);
            thirdInput = new WebviewInput(sideCdp, { probeId: "provider-live-g3" });
            await thirdInput.installProbe();
            sideInput = thirdInput;
            sideReopen = {
              restart: reopened.restart,
              binding_before: expectedBinding,
              binding_after: providerConnectionLiveSideBinding(restoredSide.value.projection.side_chat),
              main_before: mainBeforeSideChat,
              main_after: sideMainBaseline,
              history_comparison: "restart-primary-row-continuity",
            };
            await sink.record("provider-live-side-cold-reopened", sideReopen, { phase: "executing", owner: OWNER });
          }
          const sideCatalog = providerConnectionLiveSideCatalogRequired(options)
            ? await reloadProviderSideCatalog({ cdp: sideCdp, input: sideInput, sink, options, state, generation: 3 })
            : null;
          const mainBeforeRequestSurface = await observeSideChatQuoteSurface(sideCdp);
          if (!case52Stage5MainMatches(mainBeforeRequestSurface, sideMainBaseline)) {
            throw productFailure(
              "provider-live-side-catalog-main-drift",
              "Side catalog reload changed the completed Main session",
              { expected: sideMainBaseline, observed: case52Stage5MainSnapshot(mainBeforeRequestSurface) },
            );
          }
          const question = providerConnectionLiveSideChatQuestion(time);
          const sideChat = await executeCase52SideChatStage({
            cdp: sideCdp,
            input: sideInput,
            sink,
            sessionId,
            providerProfile: PROFILE,
            providerBaseUrl: options.providerBaseUrl,
            model: sideOptions.sideModel,
            apiKeyEnv: sideOptions.sideApiKeyEnv,
            promptInput: { text: question },
            timeoutMs: LIVE_TURN_TIMEOUT_MS,
            evidenceName: "provider-openai-compatible-side-chat",
          });
          if (!providerConnectionLiveSideChatMainPreserved(
            sideMainBaseline,
            mainBeforeRequestSurface,
            sideChat,
          )) {
            throw productFailure(
              "provider-live-side-chat-main-drift",
              "Side Chat did not preserve the exact completed current_time Main session",
              {
                expected: sideMainBaseline,
                before_request: case52Stage5MainSnapshot(mainBeforeRequestSurface),
                stage_baseline: sideChat.mainBaseline,
                completed: case52Stage5MainSnapshot(sideChat.completedSurface),
              },
            );
          }
          if (!providerConnectionLiveSideChatAnswerAccepted(sideChat.answer, time)) {
            throw productFailure(
              "provider-live-side-chat-answer",
              "Side Chat did not return the exact current_time tool name and time values from the Main session",
              {
                question,
                expected_answer: `Side Chat確認完了：tool=current_time / local=${time.local} / utc=${time.utc} / timezone=${time.timezone} です。`,
                actual_answer: sideChat.answer,
                current_time: time,
                binding: sideChat.binding,
              },
            );
          }
          await sink.record("provider-live-side-chat-completed", {
            owner_session_id: sessionId,
            provider_profile: PROFILE,
            provider_base_url: options.providerBaseUrl,
            model: sideOptions.sideModel,
            api_key_env: sideOptions.sideApiKeyEnv,
            question,
            answer: sideChat.answer,
            current_time: time,
            main_before_side_chat: sideMainBaseline,
            main_after_configure: case52Stage5MainSnapshot(mainAfterConfigureSurface),
            main_after_side_chat: case52Stage5MainSnapshot(sideChat.completedSurface),
            global_side_setup: sideSetup,
            ...(sideReopen === null ? {} : { side_cold_reopen: sideReopen }),
            ...(sideCatalog === null ? {} : { side_catalog: sideCatalog }),
            binding: sideChat.binding,
            command_evidence: sideChat.commandEvidence,
            screenshot: sideChat.terminal_screenshot,
          }, { phase: "executing", owner: OWNER });
        }

        if (thirdInput !== null) {
          thirdSettled = true;
          await settleGenerationResources(state, { input: thirdInput, generation: 3 });
        } else {
          secondSettled = true;
          await settleGenerationResources(state, { input: secondInput, generation: 2 });
        }
        return { acquisition: "pass", oracle: "pass", manual: "not_required" };
      } catch (error) {
        primaryError = error;
        throw error;
      } finally {
        if (!firstSettled && (firstInput !== null || firstCommands !== null)) {
          firstSettled = true;
          try {
            await settleGenerationResources(state, {
              input: firstInput,
              commandProbe: firstCommands,
              generation: 1,
              primaryError,
            });
          } catch (error) {
            if (primaryError === null) throw error;
          }
        }
        if (!secondSettled && secondInput !== null) {
          secondSettled = true;
          try {
            await settleGenerationResources(state, {
              input: secondInput,
              generation: 2,
              primaryError,
            });
          } catch (error) {
            if (primaryError === null) throw error;
          }
        }
        if (!thirdSettled && thirdInput !== null) {
          thirdSettled = true;
          try {
            await settleGenerationResources(state, { input: thirdInput, generation: 3, primaryError });
          } catch (error) {
            if (primaryError === null) throw error;
          }
        }
      }
    },
    async quiesce() {
      if (state.quiesceOutcome !== null) return structuredClone(state.quiesceOutcome);
      const resourcesPass = state.generationResources.every((resource) => resource.failures.length === 0);
      state.quiesceOutcome = {
        input: resourcesPass ? "pass" : "fail",
        resources: [{
          kind: "external-openai-compatible-provider",
          provider_base_url: options.providerBaseUrl,
          model: options.model,
          owned_by_scenario: false,
          cleanup_action: "none",
          generation_resources: structuredClone(state.generationResources),
        }],
      };
      return structuredClone(state.quiesceOutcome);
    },
    async cleanup({ context }) {
      let current = null;
      let failure = null;
      if (state.sentinelBaseline !== null) {
        try { current = await physicalFileIdentity(path.join(context.paths.workspace, SENTINEL_NAME)); }
        catch (error) { failure = errorObservation(error); }
      }
      const sentinelPass = state.sentinelBaseline === null
        || (failure === null && sameValue(current, state.sentinelBaseline));
      const quiescePass = state.quiesceOutcome?.input === "pass";
      return {
        input: sentinelPass && quiescePass ? "pass" : "fail",
        resources: [{
          kind: "provider-live-workspace-sentinel",
          baseline: state.sentinelBaseline,
          current,
          failure,
          unchanged: sentinelPass,
          quiesce_input: state.quiesceOutcome?.input ?? null,
        }],
      };
    },
  });
}
