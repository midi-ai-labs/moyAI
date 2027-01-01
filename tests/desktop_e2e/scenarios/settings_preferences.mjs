import { waitForObservation } from "../core/deadline.mjs";
import { expectedConfigCommandValues } from "../core/config_command_values.mjs";
import { DesktopE2eError } from "../core/execution.mjs";
import {
  DesktopCommandProbe,
  assertExactDesktopCommandSequence,
} from "../drivers/desktop_command_probe.mjs";
import {
  SCRIPTED_PROVIDER_MODEL_ID,
  completedCatalogRead,
  startScriptedProvider,
} from "../drivers/scripted_provider.mjs";
import {
  WebviewInput,
  assertTrustedProbeSequence,
} from "../drivers/webview_input.mjs";
import {
  TAURI_MAIN_WINDOW_CLASS,
  dragExactOwnedWindow,
  exactOwnedWindowDragObserved,
  selectSingleOwnedRootWindow,
  snapshotOwnedTopLevelWindows,
} from "../drivers/windows_native_input.mjs";
import { prepareDesktopFixture } from "./fixture.mjs";
import {
  captureScenarioScreenshot,
  selectedNavigationIdentity,
} from "./observations.mjs";
import { quiesceProviderResource } from "./provider_restart.mjs";
import { acquireInteractiveShell, requestGracefulExit } from "./shell_baseline.mjs";

export const SETTINGS_RESTORE_STABILITY_MS = 500;
export const PROVIDER_CONTEXT_BEFORE = "65536";
export const PROVIDER_CONTEXT_AFTER = "65537";
export const PROVIDER_CONTEXT_AFTER_APPROVE = "65538";
export const APPROVE_MODEL_AFTER = "e2e-approve-independent";
export const APPROVE_KEYS = Object.freeze(["base_url", "model", "provider_profile", "api_key_env",
  "context_window", "request_timeout_ms", "connect_timeout_ms", "max_retries"].map(key => `approve.${key}`));
export const MAIN_SYSTEM_PROMPT_MARKER = "e2e-main-system-prompt-marker";
export const SETTINGS_PROVIDER_PROFILE = "openai_responses";
export const SETTINGS_PROVIDER_API_KEY_ENV = "";
export const PROVIDER_PROFILE_OPTIONS = Object.freeze([
  "lm_studio",
  "openai_compatible",
  "openai_responses",
  "lm_studio_chat_completions",
]);

const PROVIDER_CONTEXT = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] input.settings-control[data-config-key="model.context_window"]',
  identity: { tag: "INPUT", configKey: "model.context_window" },
});
const MAIN_SYSTEM_PROMPT = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] textarea.settings-control[data-config-key="model.system_prompt"]',
  identity: { tag: "TEXTAREA", configKey: "model.system_prompt" },
});
const SHOW_SETTINGS = Object.freeze({
  selector: 'aside.sidebar button.settings[data-action="show-config"][title="設定"]',
  identity: { tag: "BUTTON", action: "show-config" },
});
const SETTINGS_TOOLS = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-tools"]',
  identity: { tag: "A", href: "#settings-tools" },
});
const SETTINGS_PROVIDER = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-provider"]',
  identity: { tag: "A", href: "#settings-provider" },
});
const SETTINGS_MODEL = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-model"]',
  identity: { tag: "A", href: "#settings-model" },
});
const SETTINGS_APPROVE = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-approve"]',
  identity: { tag: "A", href: "#settings-approve" },
});
const APPROVE_MODEL = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] input.settings-control[data-config-key="approve.model"]',
  identity: { tag: "INPUT", configKey: "approve.model" },
});
const DOCLING_CHECKBOX = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] input.settings-control[type="checkbox"][data-config-key="docling.enabled"]',
  identity: { tag: "INPUT", configKey: "docling.enabled" },
});
const DOCLING_TOGGLE = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] label.settings-toggle[data-config-key="docling.enabled"]',
  identity: { tag: "LABEL", configKey: "docling.enabled" },
});
const CLOSE_SETTINGS = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] button[data-action="close-overlay"]',
  identity: { tag: "BUTTON", action: "close-overlay" },
});
const SAVE_GLOBAL_CONFIG = Object.freeze({
  selector: '[role="dialog"][aria-labelledby="config-dialog-title"] button[data-action="save-global-config"]',
  identity: { tag: "BUTTON", action: "save-global-config" },
});
const CANCEL_DIRTY_CLOSE = Object.freeze({
  selector: '[role="alertdialog"][aria-labelledby="settings-close-confirm-title"] button[data-action="cancel-local-confirm"]',
  identity: { tag: "BUTTON", action: "cancel-local-confirm" },
});
const CONFIRM_DISCARD_CLOSE = Object.freeze({
  selector: '[role="alertdialog"][aria-labelledby="settings-close-confirm-title"] button[data-action="confirm-settings-discard-close"]',
  identity: { tag: "BUTTON", action: "confirm-settings-discard-close" },
});

function sameValue(left, right) {
  return JSON.stringify(left) === JSON.stringify(right);
}

function delay(milliseconds) {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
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

function fieldValue(projection, key) {
  const rows = Array.isArray(projection?.config_fields) ? projection.config_fields : [];
  const matches = rows.filter((row) => row?.key === key);
  return matches.length === 1 ? matches[0].value : null;
}

function configValues(projection, overrides = {}) {
  const fields = Array.isArray(projection?.config_fields) ? projection.config_fields : [];
  return fields.map((field) => ({
    key: field.key,
    text: Object.hasOwn(overrides, field.key) ? overrides[field.key] : field.value,
  }));
}

function sameConfigOwner(left, right) {
  return left?.workspacePath === right?.workspacePath
    && left?.sessionId === right?.sessionId;
}

function advancedConfigGeneration(current, baseline) {
  return sameConfigOwner(current, baseline)
    && typeof current?.configGeneration === "string"
    && current.configGeneration.length > 0
    && current.configGeneration !== baseline?.configGeneration;
}

function errorFree(surface) {
  return surface?.visible_fatal_count === 0
    && surface?.visible_recoverable_error_count === 0
    && surface?.visible_validation_error_count === 0;
}

function networkStillZero(ledger) {
  return Array.isArray(ledger) && ledger.length === 0;
}

// Approve uses the host context window once configured. Only its catalog
// lookup is expected here, never an inference or a Docling request.
const PRIVATE_CATALOG_PATHS = ["/credential-clear-side_chat", "/credential-clear-model"];

export function settingsNetworkMatches(surface, ledger) {
  return networkStillZero(ledger) || (surface?.projection?.approve_model_configured === true
    && Array.isArray(ledger) && ledger.every(row => completedCatalogRead(row)
      || PRIVATE_CATALOG_PATHS.some(base => completedCatalogRead(row, base))));
}

export function settingsPreferencesFixtureConfig(baseUrl) {
  return `[model]
base_url = ${JSON.stringify(baseUrl)}
model = ${JSON.stringify(SCRIPTED_PROVIDER_MODEL_ID)}
provider_profile = ${JSON.stringify(SETTINGS_PROVIDER_PROFILE)}
connect_timeout_ms = 1000
request_timeout_ms = 30000
context_window = ${PROVIDER_CONTEXT_BEFORE}
supports_tools = false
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
base_url = ${JSON.stringify(baseUrl)}
timeout_ms = 1000

[mcp]
enabled = false
`;
}

export async function observeSettingsPreferencesSurface(cdp) {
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
    const identity = (element) => ({
      tag: element instanceof Element ? element.tagName.toUpperCase() : '',
      id: element instanceof Element && element.id ? element.id : null,
      action: element instanceof HTMLElement ? (element.dataset.action ?? null) : null,
      focusKey: element instanceof HTMLElement ? (element.dataset.focusKey ?? null) : null,
      configKey: element instanceof HTMLElement ? (element.dataset.configKey ?? null) : null,
      href: element instanceof HTMLAnchorElement ? element.getAttribute('href') : null,
    });
    const rows = (selector) => Array.from(document.querySelectorAll(selector));
    const one = (selector) => {
      const matches = rows(selector);
      const node = matches.length === 1 ? matches[0] : null;
      return { count: matches.length, visible: visible(node), node };
    };
    const input = (selector) => {
      const found = one(selector);
      return {
        count: found.count,
        visible: found.visible,
        enabled: found.node instanceof HTMLInputElement && !found.node.disabled && !found.node.readOnly,
        config_key: found.node instanceof HTMLInputElement ? found.node.dataset.configKey ?? null : null,
        type: found.node instanceof HTMLInputElement ? found.node.type : null,
        value: found.node instanceof HTMLInputElement ? found.node.value : null,
        checked: found.node instanceof HTMLInputElement && found.node.type === 'checkbox' ? found.node.checked : null,
      };
    };
    const select = (selector) => {
      const found = one(selector);
      return {
        count: found.count,
        visible: found.visible,
        enabled: found.node instanceof HTMLSelectElement && !found.node.disabled,
        value: found.node instanceof HTMLSelectElement ? found.node.value : null,
        options: found.node instanceof HTMLSelectElement
          ? Array.from(found.node.options).map((option) => option.value)
          : [],
      };
    };
    const textarea = (selector) => {
      const found = one(selector);
      return {
        count: found.count,
        visible: found.visible,
        enabled: found.node instanceof HTMLTextAreaElement && !found.node.disabled && !found.node.readOnly,
        value: found.node instanceof HTMLTextAreaElement ? found.node.value : null,
      };
    };
    const button = (selector) => {
      const found = one(selector);
      return {
        count: found.count,
        visible: found.visible,
        enabled: found.node instanceof HTMLButtonElement && !found.node.disabled && found.node.getAttribute('aria-disabled') !== 'true',
      };
    };
    const providerDialog = one('[role="dialog"][aria-labelledby="provider-dialog-title"]');
    const settingsDialog = one('[role="dialog"][aria-labelledby="config-dialog-title"]');
    const settingsEntry = one('aside.sidebar button.settings[data-action="show-config"]');
    const settingsProviderLink = one('[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-provider"]');
    const settingsSideChatLink = one('[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-side-chat"]');
    const settingsApproveLink = one('[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-approve"]');
    const approveInheritance = one('[role="dialog"][aria-labelledby="config-dialog-title"] [data-settings-passive="approve-config-inheritance"]');
    const approveControls = rows('[role="dialog"][aria-labelledby="config-dialog-title"] #settings-approve .settings-control[data-config-key^="approve."]');
    const settingsToolsLink = one('[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-tools"]');
    const settingsNavigationGroups = rows('[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav > .settings-nav-group[role="heading"][aria-level="3"]');
    const settingsSessionOverridesLink = one('[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-session-scope"]');
    const settingsWindowLink = one('[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-desktop"]');
    const closeConfirmation = one('[role="alertdialog"][aria-labelledby="settings-close-confirm-title"]');
    const doclingLabel = one('[role="dialog"][aria-labelledby="config-dialog-title"] label.settings-toggle[data-config-key="docling.enabled"]');
    const doclingInput = one('[role="dialog"][aria-labelledby="config-dialog-title"] input.settings-control[type="checkbox"][data-config-key="docling.enabled"]');
    const doclingReadinessStatus = one('[role="dialog"][aria-labelledby="config-dialog-title"] #docling-readiness-status[data-settings-live-region="docling-readiness"]');
    const titlebarDrag = one('.app-titlebar .titlebar-drag[data-drag-region]');
    const dragRect = titlebarDrag.node instanceof HTMLElement ? titlebarDrag.node.getBoundingClientRect() : null;
    return {
      projection,
      selected_navigation: (() => {
        const selected = rows('button.nav-row[aria-current="page"][data-action="session"], button.nav-row[aria-current="page"][data-action="chat-session"]');
        return selected.map(identity);
      })(),
      settings_entry: {
        count: settingsEntry.count,
        visible: settingsEntry.visible,
        enabled: settingsEntry.node instanceof HTMLButtonElement && !settingsEntry.node.disabled,
        text: settingsEntry.node instanceof HTMLElement ? settingsEntry.node.innerText.trim() : null,
        title: settingsEntry.node instanceof HTMLElement ? settingsEntry.node.getAttribute('title') : null,
      },
      provider: {
        dialog_count: providerDialog.count,
        dialog_visible: providerDialog.visible,
        profile: select('[role="dialog"][aria-labelledby="provider-dialog-title"] #provider-profile'),
        api_key_env: input('[role="dialog"][aria-labelledby="provider-dialog-title"] #provider-api-key-env'),
        context: input('[role="dialog"][aria-labelledby="provider-dialog-title"] #provider-context-window'),
        max_output_tokens: input('[role="dialog"][aria-labelledby="provider-dialog-title"] #provider-max-output-tokens'),
        save: button('[role="dialog"][aria-labelledby="provider-dialog-title"] button[data-action="save-provider-global"]'),
        load_models: button('[role="dialog"][aria-labelledby="provider-dialog-title"] button[data-action="load-provider-models"]'),
        close: button('[role="dialog"][aria-labelledby="provider-dialog-title"] button[data-action="close-overlay"]'),
      },
      settings: {
        dialog_count: settingsDialog.count,
        dialog_visible: settingsDialog.visible,
        dialog_inert: settingsDialog.node instanceof HTMLElement && settingsDialog.node.closest('[inert]') !== null,
        profile: select('[role="dialog"][aria-labelledby="config-dialog-title"] .settings-control[data-config-key="model.provider_profile"]'),
        api_key_env: input('[role="dialog"][aria-labelledby="config-dialog-title"] .settings-control[data-config-key="model.api_key_env"]'),
        connection_fields: ["model.base_url", "model.api_key_env", "side_chat.base_url", "side_chat.api_key_env"].map(key => ({ key,
          ...input('[role="dialog"][aria-labelledby="config-dialog-title"] .settings-control[data-config-key="' + key + '"]') })),
        context: input('[role="dialog"][aria-labelledby="config-dialog-title"] .settings-control[data-config-key="model.context_window"]'),
        system_prompt: textarea('[role="dialog"][aria-labelledby="config-dialog-title"] .settings-control[data-config-key="model.system_prompt"]'),
        max_output_tokens: input('[role="dialog"][aria-labelledby="config-dialog-title"] .settings-control[data-config-key="model.max_output_tokens"]'),
        docling: input('[role="dialog"][aria-labelledby="config-dialog-title"] input.settings-control[data-config-key="docling.enabled"]'),
        docling_label: {
          count: doclingLabel.count,
          visible: doclingLabel.visible,
          config_key: doclingLabel.node instanceof HTMLLabelElement ? doclingLabel.node.dataset.configKey ?? null : null,
          associated_input: doclingInput.count === 1 && doclingInput.node instanceof HTMLInputElement
            && doclingLabel.node instanceof HTMLLabelElement && doclingLabel.node.control === doclingInput.node,
          text: doclingLabel.node instanceof HTMLElement ? doclingLabel.node.innerText.trim() : null,
        },
        docling_readiness: {
          button: button('[role="dialog"][aria-labelledby="config-dialog-title"] button[data-action="check-docling-readiness"][aria-controls="docling-readiness-status"]'),
          status_count: doclingReadinessStatus.count,
          status_visible: doclingReadinessStatus.visible,
          status: doclingReadinessStatus.node instanceof HTMLElement
            ? doclingReadinessStatus.node.dataset.doclingReadinessStatus ?? null
            : null,
          aria_busy: doclingReadinessStatus.node instanceof HTMLElement
            ? doclingReadinessStatus.node.getAttribute('aria-busy')
            : null,
          text: doclingReadinessStatus.node instanceof HTMLElement ? doclingReadinessStatus.node.innerText.trim() : null,
        },
        dirty_badge_visible: rows('[role="dialog"][aria-labelledby="config-dialog-title"] .dirty-badge.visible').filter(visible).length === 1,
        save: button('[role="dialog"][aria-labelledby="config-dialog-title"] button[data-action="save-global-config"]'),
        discard: button('[role="dialog"][aria-labelledby="config-dialog-title"] button[data-action="discard-config-draft"]:not([hidden])'),
        close: button('[role="dialog"][aria-labelledby="config-dialog-title"] button[data-action="close-overlay"]'),
        approve: {
          fields: approveControls.map(node => ({ key: node.dataset.configKey, value: node.value,
            enabled: !node.disabled && !node.readOnly, tag: node.tagName })),
          inheritance: { count: approveInheritance.count,
            text: approveInheritance.node instanceof HTMLElement ? approveInheritance.node.innerText.trim() : null },
        },
        navigation: {
          groups: {
            count: settingsNavigationGroups.length,
            visible_count: settingsNavigationGroups.filter(visible).length,
            texts: settingsNavigationGroups.map((node) => node instanceof HTMLElement ? node.textContent.trim() : null),
          },
          provider: { count: settingsProviderLink.count, visible: settingsProviderLink.visible, text: settingsProviderLink.node instanceof HTMLElement ? settingsProviderLink.node.innerText.trim() : null },
          side_chat: { count: settingsSideChatLink.count, visible: settingsSideChatLink.visible, text: settingsSideChatLink.node instanceof HTMLElement ? settingsSideChatLink.node.innerText.trim() : null },
          approve: { count: settingsApproveLink.count, visible: settingsApproveLink.visible, text: settingsApproveLink.node instanceof HTMLElement ? settingsApproveLink.node.innerText.trim() : null },
          tools: { count: settingsToolsLink.count, visible: settingsToolsLink.visible, text: settingsToolsLink.node instanceof HTMLElement ? settingsToolsLink.node.innerText.trim() : null },
          session_overrides: { count: settingsSessionOverridesLink.count, visible: settingsSessionOverridesLink.visible, text: settingsSessionOverridesLink.node instanceof HTMLElement ? settingsSessionOverridesLink.node.innerText.trim() : null },
          window: { count: settingsWindowLink.count, visible: settingsWindowLink.visible, text: settingsWindowLink.node instanceof HTMLElement ? settingsWindowLink.node.innerText.trim() : null },
        },
      },
      close_confirmation: {
        count: closeConfirmation.count,
        visible: closeConfirmation.visible,
        cancel: button('[role="alertdialog"][aria-labelledby="settings-close-confirm-title"] button[data-action="cancel-local-confirm"]'),
        discard_close: button('[role="alertdialog"][aria-labelledby="settings-close-confirm-title"] button[data-action="confirm-settings-discard-close"]'),
      },
      titlebar: {
        drag_count: titlebarDrag.count,
        drag_visible: titlebarDrag.visible,
        drag_rect: dragRect === null ? null : {
          left: dragRect.left,
          top: dragRect.top,
          width: dragRect.width,
          height: dragRect.height,
        },
        screen: {
          x: window.screenX,
          y: window.screenY,
          outer_width: window.outerWidth,
          outer_height: window.outerHeight,
          avail_left: window.screen.availLeft,
          avail_top: window.screen.availTop,
          avail_width: window.screen.availWidth,
          avail_height: window.screen.availHeight,
        },
      },
      active: identity(document.activeElement),
      visible_dialog_count: rows('[role="dialog"], [role="alertdialog"]').filter(visible).length,
      visible_backdrop_count: rows('.modal-backdrop').filter(visible).length,
      visible_fatal_count: rows('.fatal').filter(visible).length,
      visible_recoverable_error_count: rows('.ui-error-notice').filter(visible).length,
      visible_validation_error_count: rows('.validation.error').filter(visible).length,
    };
  })()`);
}

export function shellReadyForPreferences(surface, ledger) {
  return networkStillZero(ledger)
    && errorFree(surface)
    && surface?.projection?.overlay === "none"
    && surface?.visible_dialog_count === 0
    && surface?.visible_backdrop_count === 0
    && surface?.settings_entry?.count === 1
    && surface.settings_entry.visible === true
    && surface.settings_entry.enabled === true
    && surface.settings_entry.text === "設定"
    && surface.settings_entry.title === "設定";
}

export function shellReadyForSettingsDrag(surface, ledger) {
  const rect = surface?.titlebar?.drag_rect;
  return shellReadyForPreferences(surface, ledger)
    && surface?.titlebar?.drag_count === 1
    && surface?.titlebar?.drag_visible === true
    && Number.isFinite(rect?.left)
    && Number.isFinite(rect?.top)
    && Number.isFinite(rect?.width)
    && rect.width >= 32
    && Number.isFinite(rect?.height)
    && rect.height >= 16;
}

export function settingsTriggerRestoredShellReady(surface, ledger) {
  return shellReadyForSettingsDrag(surface, ledger)
    && surface?.active?.tag === "BUTTON"
    && surface.active.action === "show-config";
}

export function providerEditorReady(surface, ledger, expectedContext = PROVIDER_CONTEXT_BEFORE) {
  return networkStillZero(ledger)
    && errorFree(surface)
    && surface?.projection?.overlay === "provider"
    && surface?.provider?.dialog_count === 1
    && surface.provider.dialog_visible === true
    && surface.provider.profile.count === 1
    && surface.provider.profile.visible === true
    && surface.provider.profile.enabled === true
    && surface.provider.profile.value === SETTINGS_PROVIDER_PROFILE
    && sameValue(surface.provider.profile.options, PROVIDER_PROFILE_OPTIONS)
    && surface.provider.api_key_env.count === 1
    && surface.provider.api_key_env.visible === true
    && surface.provider.api_key_env.enabled === true
    && surface.provider.api_key_env.value === SETTINGS_PROVIDER_API_KEY_ENV
    && surface.provider.context.count === 1
    && surface.provider.context.visible === true
    && surface.provider.context.enabled === true
    && surface.provider.context.value === expectedContext
    && surface.provider.max_output_tokens.count === 0
    && surface.provider.max_output_tokens.visible === false
    && surface.provider.save.count === 1
    && surface.provider.save.visible === true
    && surface.provider.load_models.count === 1
    && surface.provider.close.count === 1
    && surface?.visible_dialog_count === 1;
}

export function preferencesReady(
  surface,
  ledger,
  { contextWindow, doclingEnabled, systemPrompt = MAIN_SYSTEM_PROMPT_MARKER,
    approveConfigured = false, approveModel = null, approveSnapshot = null },
) {
  return settingsNetworkMatches(surface, ledger)
    && errorFree(surface)
    && surface?.projection?.overlay === "config"
    && surface?.settings?.dialog_count === 1
    && surface.settings.dialog_visible === true
    && surface.settings.profile.count === 1
    && surface.settings.profile.visible === true
    && surface.settings.profile.enabled === true
    && surface.settings.profile.value === SETTINGS_PROVIDER_PROFILE
    && sameValue(surface.settings.profile.options, PROVIDER_PROFILE_OPTIONS)
    && surface.settings.api_key_env.count === 1
    && surface.settings.api_key_env.visible === true
    && surface.settings.api_key_env.enabled === true
    && surface.settings.api_key_env.value === SETTINGS_PROVIDER_API_KEY_ENV
    && surface.settings.context.count === 1
    && surface.settings.context.value === contextWindow
    && surface.settings.system_prompt.count === 1
    && surface.settings.system_prompt.visible === true
    && surface.settings.system_prompt.enabled === true
    && surface.settings.system_prompt.value === systemPrompt
    && surface.settings.max_output_tokens.count === 0
    && surface.settings.max_output_tokens.visible === false
    && surface.settings.docling.count === 1
    && surface.settings.docling.checked === doclingEnabled
    && surface.settings.dirty_badge_visible === false
    && surface.settings.save.count === 1
    && surface.settings.save.enabled === false
    && surface.settings.discard.count === 0
    && surface.settings.close.count === 1
    && surface.settings.navigation?.groups?.count === 3
    && surface.settings.navigation.groups.visible_count === 3
    && sameValue(surface.settings.navigation.groups.texts, [
      "共通設定",
      "チャットごとの設定",
      "画面設定",
    ])
    && surface.settings.navigation?.provider?.count === 1
    && surface.settings.navigation.provider.visible === true
    && surface.settings.navigation.provider.text === "Main（メイン）"
    && surface.settings.navigation?.side_chat?.count === 1
    && surface.settings.navigation.side_chat.visible === true
    && surface.settings.navigation.side_chat.text === "Sub（サイドチャット）"
    && approvePreferencesReady(surface, { configured: approveConfigured, model: approveModel, snapshot: approveSnapshot })
    && surface.settings.navigation?.tools?.count === 1
    && surface.settings.navigation.tools.visible === true
    && surface.settings.navigation.tools.text === "ツール"
    && surface.settings.navigation?.session_overrides?.count === 1
    && surface.settings.navigation.session_overrides.visible === true
    && surface.settings.navigation.session_overrides.text === "現在のチャット"
    && surface.settings.navigation?.window?.count === 1
    && surface.settings.navigation.window.visible === true
    && surface.settings.navigation.window.text === "ウィンドウ"
    && surface?.close_confirmation?.count === 0
    && surface?.visible_dialog_count === 1
    && fieldValue(surface.projection, "model.context_window") === contextWindow
    && fieldValue(surface.projection, "model.system_prompt") === systemPrompt
    && fieldValue(surface.projection, "model.provider_profile") === SETTINGS_PROVIDER_PROFILE
    && fieldValue(surface.projection, "model.api_key_env") === SETTINGS_PROVIDER_API_KEY_ENV
    && fieldValue(surface.projection, "docling.enabled") === String(doclingEnabled);
}

export function approveFields(projection) {
  return APPROVE_KEYS.map(key => ({ key, text: fieldValue(projection, key) }));
}

export function approvePreferencesReady(surface, { configured = false, model = null, snapshot = null } = {}) {
  const settings = surface?.settings, projection = surface?.projection;
  const rows = settings?.approve?.fields;
  return projection?.approve_model_configured === configured
    && settings?.navigation?.approve?.count === 1 && settings.navigation.approve.visible === true
    && settings.navigation.approve.text === "Approve（承認）"
    && Array.isArray(rows) && rows.length === APPROVE_KEYS.length
    && APPROVE_KEYS.every(key => rows.filter(row => row.key === key).length === 1
      && rows.find(row => row.key === key).enabled === true
      && rows.find(row => row.key === key).tag === (key === "approve.provider_profile" ? "SELECT" : "INPUT")
      && rows.find(row => row.key === key).value === fieldValue(projection, key))
    && settings.approve.inheritance?.count === 1
    && (configured ? settings.approve.inheritance.text?.includes("Mainのモデル変更はApproveに反映されません")
      : settings.approve.inheritance.text?.includes("Approveは未設定のため、実行時のMain"))
    && (configured || APPROVE_KEYS.every(key => fieldValue(projection, key) === fieldValue(projection, key.replace("approve.", "model."))))
    && (model === null || fieldValue(projection, "approve.model") === model)
    && (snapshot === null || sameValue(approveFields(projection), snapshot));
}

export function dirtyDoclingPreferencesReady(surface, ledger, expectedTarget, expectedPersisted = false) {
  return networkStillZero(ledger)
    && errorFree(surface)
    && surface?.projection?.overlay === "config"
    && sameValue(surface?.projection?.config_target, expectedTarget)
    && surface?.settings?.dialog_count === 1
    && surface.settings.docling.count === 1
    && surface.settings.docling.checked === true
    && surface.settings.dirty_badge_visible === true
    && surface.settings.save.enabled === true
    && surface.settings.discard.count === 1
    && surface.settings.discard.enabled === true
    && surface.settings.system_prompt.value === MAIN_SYSTEM_PROMPT_MARKER
    && surface?.close_confirmation?.count === 0
    && fieldValue(surface.projection, "docling.enabled") === String(expectedPersisted);
}

export function dirtyCloseGuardReady(surface, ledger, expectedTarget) {
  return networkStillZero(ledger)
    && errorFree(surface)
    && surface?.projection?.overlay === "config"
    && sameValue(surface?.projection?.config_target, expectedTarget)
    && surface?.settings?.dialog_count === 1
    && surface.settings.dialog_inert === true
    && surface.settings.docling.checked === true
    && surface.settings.system_prompt.value === MAIN_SYSTEM_PROMPT_MARKER
    && surface.settings.dirty_badge_visible === true
    && surface?.close_confirmation?.count === 1
    && surface.close_confirmation.visible === true
    && surface.close_confirmation.cancel.count === 1
    && surface.close_confirmation.cancel.enabled === true
    && surface.close_confirmation.discard_close.count === 1
    && surface.close_confirmation.discard_close.enabled === true
    && surface?.visible_dialog_count === 2;
}

export function savedPreferencesReady(surface, ledger, baselineTarget) {
  return networkStillZero(ledger)
    && errorFree(surface)
    && surface?.projection?.overlay === "config"
    && advancedConfigGeneration(surface?.projection?.config_target, baselineTarget)
    && fieldValue(surface.projection, "model.context_window") === PROVIDER_CONTEXT_AFTER
    && fieldValue(surface.projection, "model.system_prompt") === MAIN_SYSTEM_PROMPT_MARKER
    && fieldValue(surface.projection, "docling.enabled") === "true"
    && surface?.settings?.context?.value === PROVIDER_CONTEXT_AFTER
    && surface?.settings?.system_prompt?.value === MAIN_SYSTEM_PROMPT_MARKER
    && surface?.settings?.docling?.checked === true
    && surface?.settings?.dirty_badge_visible === false
    && surface?.settings?.save?.enabled === false
    && approvePreferencesReady(surface)
    && surface?.close_confirmation?.count === 0;
}

export function createStablePreferencesDecision({
  expectedContext = PROVIDER_CONTEXT_AFTER,
  expectedDocling = true,
  expectedSystemPrompt = MAIN_SYSTEM_PROMPT_MARKER,
  expectedApproveConfigured = false,
  expectedApproveModel = null,
  expectedApproveSnapshot = null,
  minimumStableMs = SETTINGS_RESTORE_STABILITY_MS,
  now = () => Date.now(),
} = {}) {
  if (!Number.isFinite(minimumStableMs) || minimumStableMs <= 0) throw new TypeError("minimum stable duration must be positive");
  let acceptedSince = null;
  return ({ surface, ledger }) => {
    const accepted = preferencesReady(surface, ledger, {
      contextWindow: expectedContext,
      doclingEnabled: expectedDocling,
      systemPrompt: expectedSystemPrompt,
      approveConfigured: expectedApproveConfigured,
      approveModel: expectedApproveModel,
      approveSnapshot: expectedApproveSnapshot,
    });
    if (!accepted) {
      acceptedSince = null;
      if (!settingsNetworkMatches(surface, ledger) || (surface && !errorFree(surface))) return "fail";
      return "pending";
    }
    const observedAt = now();
    if (acceptedSince === null) {
      acceptedSince = observedAt;
      return "pending";
    }
    return observedAt - acceptedSince >= minimumStableMs ? "pass" : "pending";
  };
}

export function expectedProviderGlobalSave(surface, contextWindow = PROVIDER_CONTEXT_AFTER) {
  const projection = surface?.projection;
  const selectedModelId = projection?.provider_model_ids?.[projection?.provider_selected_index];
  if (!projection?.config_target || typeof selectedModelId !== "string" || selectedModelId.length === 0) {
    throw new TypeError("provider save expectation requires one selected model and config target");
  }
  return {
    command: "save_provider_global",
    args: {
      input: {
        baseUrl: projection.provider_base_url,
        providerProfile: projection.provider_profile,
        apiKeyEnv: projection.provider_api_key_env,
        contextWindow,
        selectedModelId,
      },
      expectedTarget: structuredClone(projection.config_target),
      draftValues: configValues(projection),
    },
  };
}

export function expectedResetThenClose(surface) {
  const projection = surface?.projection;
  if (!projection?.config_target) throw new TypeError("dirty close expectation requires a config target");
  return [
    {
      command: "reset_config_draft",
      args: {
        values: configValues(projection),
        expectedTarget: structuredClone(projection.config_target),
      },
    },
    { command: "close_overlay", args: {} },
  ];
}

export function expectedGlobalSave(surface, overrides = { "docling.enabled": "true" }, options = {}) {
  const projection = surface?.projection;
  if (!projection?.config_target) throw new TypeError("global save expectation requires a config target");
  return {
    command: "save_global_config",
    args: {
      values: expectedConfigCommandValues(projection, overrides, options),
      expectedTarget: structuredClone(projection.config_target),
    },
  };
}

export function privateConnectionRegressionStages({ baseUrl, role, originalUrl, originalApi, apiReference }) {
  return [
    { name: "seed", url: `${baseUrl}/credential-seed-${role}`, api: apiReference, editApi: true },
    { name: "explicit-same-reference", url: `${baseUrl}/credential-reuse-${role}`, api: apiReference, editApi: true },
    { name: "url-only", url: `${baseUrl}/credential-clear-${role}`, api: "", editApi: false },
    // The preceding URL-only save has already cleared the API field. Backspace
    // on an empty field emits no input change and cannot declare explicit intent.
    { name: "restore", url: originalUrl, api: originalApi, editApi: originalApi !== "" },
  ];
}

export function savedPrivateConnectionReady(surface, ledger, { role, baseUrl, apiKeyEnv, baselineTarget }) {
  return settingsNetworkMatches(surface, ledger) && errorFree(surface) && surface?.projection?.overlay === "config"
    && advancedConfigGeneration(surface.projection.config_target, baselineTarget)
    && surface.settings?.dirty_badge_visible === false && surface.settings.save?.enabled === false
    && [[`${role}.base_url`, baseUrl], [`${role}.api_key_env`, apiKeyEnv]].every(([key, value]) => {
      const fields = surface.settings.connection_fields?.filter(field => field.key === key);
      return fieldValue(surface.projection, key) === value && fields?.length === 1 && fields[0].count === 1 && fields[0].value === value;
    });
}

function classifyObservationFailure(error, code, message) {
  if (error?.code === "observation-timeout" && error?.evidence?.last_error === null) {
    return productFailure(code, message, error.evidence);
  }
  return error;
}

export async function waitForProductStage({ label, timeoutMs = 10_000, sample, decide, code, message }) {
  let terminal = "pending";
  let observed;
  try {
    observed = await waitForObservation({
      label,
      timeoutMs,
      pollMs: 75,
      retrySampleErrors: false,
      sample,
      accept: (value) => {
        // A refused write leaves the old values and generation in place. Report
        // the failed save before drawing conclusions about the saved fields.
        const projection = value?.surface?.projection;
        if (projection?.status_message?.startsWith("config save failed:")) {
          throw productFailure("settings-config-save-failed", "Desktop could not save the global configuration", {
            label, status_message: projection.status_message, config_generation: projection.config_target?.configGeneration,
          });
        }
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

function surfaceDecision(predicate) {
  return (sample) => {
    if (!settingsNetworkMatches(sample?.surface, sample?.ledger) || (sample?.surface && !errorFree(sample.surface))) return "fail";
    return predicate(sample?.surface, sample?.ledger) ? "pass" : "pending";
  };
}

export function smallSettingsEditorWithinViewport(target, configKey, visualTag = "INPUT") {
  const observed = target?.observation;
  const rect = observed?.rect;
  const clip = observed?.scroll_clip;
  const viewport = observed?.viewport;
  if (observed?.count !== 1 || observed.connected !== true || observed.visible !== true
    || observed.enabled !== true || !["INPUT", "LABEL"].includes(visualTag) || observed.identity?.tag !== visualTag
    || observed.identity.configKey !== configKey
    || ![rect?.left, rect?.top, rect?.right, rect?.bottom, rect?.width, rect?.height,
      clip?.left, clip?.top, clip?.right, clip?.bottom, viewport?.width, viewport?.height].every(Number.isFinite)) return false;
  // Compact text inputs and the visible labels of custom switches must fit wholly inside the scroll viewport.
  // A textarea's center or caret has a different visibility contract.
  return rect.width > 0 && rect.height > 0
    && rect.right > rect.left && rect.bottom > rect.top
    && rect.left >= Math.max(0, clip.left) && rect.top >= Math.max(0, clip.top)
    && rect.right <= Math.min(viewport.width, clip.right)
    && rect.bottom <= Math.min(viewport.height, clip.bottom);
}

export function settingsToggleLabelAssociated(label, input, configKey) {
  return label?.count === 1 && label.config_key === configKey && label.associated_input === true
    && input?.count === 1 && input.config_key === configKey && input.type === "checkbox"
    && input.enabled === true && typeof input.checked === "boolean";
}

async function waitForSmallSettingsEditor({ input, cdp, provider, locator, visualLocator = locator, label, predicate = () => true }) {
  return waitForProductStage({
    label,
    sample: async () => ({
      surface: await observeSettingsPreferencesSurface(cdp),
      ledger: provider.requestLedger,
      editor: await input.observeExactTarget(visualLocator),
    }),
    decide: (sample) => surfaceDecision((surface, ledger) => predicate(surface, ledger)
      && smallSettingsEditorWithinViewport(sample.editor, locator.identity.configKey, visualLocator.identity.tag)
      && (visualLocator === locator || settingsToggleLabelAssociated(
        surface?.settings?.docling_label, surface?.settings?.docling, locator.identity.configKey,
      )))(sample),
    code: "settings-category-editor-outside-viewport",
    message: "Settings category navigation did not expose the complete compact editor before any subsequent keyboard input",
  });
}

export function trustedClickProbeEvents(locator) {
  const expected = [
    { type: "pointerdown", identity: locator.identity, button: 0, buttons: 1 },
    { type: "pointerup", identity: locator.identity, button: 0, buttons: 0 },
    { type: "click", identity: locator.identity, button: 0, buttons: 0 },
  ];
  if (locator.forwardedClickIdentity !== undefined) {
    expected.push({
      type: "click",
      identity: locator.forwardedClickIdentity,
      button: 0,
      buttons: 0,
    });
  }
  return expected;
}

async function trustedClick(input, locator) {
  const start = (await input.snapshotProbe()).sequence;
  const target = await input.click(locator);
  const snapshot = await input.snapshotProbe(start);
  const probe = assertTrustedProbeSequence(snapshot, {
    afterSequence: start,
    expected: trustedClickProbeEvents(locator),
  });
  return { target, probe, sequence: snapshot.sequence };
}

function digitEvents(text, identity) {
  return Array.from(text).flatMap((character) => [
    { type: "keydown", identity, key: character, code: `Digit${character}` },
    { type: "input", identity, inputType: "insertText", data: character },
    { type: "keyup", identity, key: character, code: `Digit${character}` },
  ]);
}

function assertFocusedSettingsControl(snapshot, locator) {
  if (!Object.entries(locator.identity).every(([field, value]) => snapshot.active?.[field] === value)) {
    throw new DesktopE2eError("harness", "settings-text-focus-owner", "Settings keyboard input requires the exact already-focused control", { locator, active: snapshot.active });
  }
}

export async function trustedReplaceFocusedSettingsDigits(input, locator, text) {
  if (!/^\d+$/.test(text)) throw new TypeError("trusted replacement requires decimal digits");
  const before = await input.snapshotProbe();
  assertFocusedSettingsControl(before, locator);
  const start = before.sequence;
  await input.keyDown("Control");
  try { await input.pressKey("a"); } finally { await input.keyUp("Control"); }
  await input.typeText(text);
  const snapshot = await input.snapshotProbe(start);
  const probe = assertTrustedProbeSequence(snapshot, {
    afterSequence: start,
    expected: [
      { type: "keydown", identity: locator.identity, key: "Control", code: "ControlLeft" },
      { type: "keydown", identity: locator.identity, key: "a", code: "KeyA" },
      { type: "keyup", identity: locator.identity, key: "a", code: "KeyA" },
      { type: "keyup", identity: locator.identity, key: "Control", code: "ControlLeft" },
      ...digitEvents(text, locator.identity),
    ],
  });
  return { input_kind: "trusted-keyboard", initial_focus: before.active, probe, sequence: snapshot.sequence };
}

export async function trustedTypeFocusedSettingsText(input, locator, text) {
  if (!/^[a-z0-9-]+$/.test(text)) throw new TypeError("Settings keyboard fixture requires lowercase ASCII, digits, or hyphens");
  const before = await input.snapshotProbe();
  assertFocusedSettingsControl(before, locator);
  // Tab already acquired this editor. Keyboard input has no pointer center and must not
  // force a second click on a partly clipped textarea whose caret is visible.
  const typing = await input.typeText(text);
  const probe = assertTrustedProbeSequence(await input.snapshotProbe(before.sequence), {
    afterSequence: before.sequence,
    expected: Array.from(text).flatMap((character) => [
      { type: "keydown", identity: locator.identity, key: character },
      { type: "input", identity: locator.identity, inputType: "insertText", data: character },
      { type: "keyup", identity: locator.identity, key: character },
    ]),
  });
  return { input_kind: "trusted-keyboard", initial_focus: before.active, typing, probe };
}

export async function trustedReplaceFocusedSettingsText(input, locator, text) {
  const before = await input.snapshotProbe();
  assertFocusedSettingsControl(before, locator);
  await input.keyDown("Control");
  try { await input.pressKey("a"); } finally { await input.keyUp("Control"); }
  const selection = assertTrustedProbeSequence(await input.snapshotProbe(before.sequence), {
    afterSequence: before.sequence, expected: [
      { type: "keydown", identity: locator.identity, key: "Control", code: "ControlLeft" },
      { type: "keydown", identity: locator.identity, key: "a", code: "KeyA" },
      { type: "keyup", identity: locator.identity, key: "a", code: "KeyA" },
      { type: "keyup", identity: locator.identity, key: "Control", code: "ControlLeft" },
    ],
  });
  const typing = await trustedTypeFocusedSettingsText(input, locator, text);
  return { initial_focus: before.active, selection, typing };
}

export async function trustedToggleFocusedSettingsCheckbox(input, locator) {
  const before = await input.snapshotProbe();
  assertFocusedSettingsControl(before, locator);
  await input.pressKey(" ");
  const probe = assertTrustedProbeSequence(await input.snapshotProbe(before.sequence), {
    afterSequence: before.sequence, expected: [
      { type: "keydown", identity: locator.identity, key: " ", code: "Space" },
      { type: "keyup", identity: locator.identity, key: " ", code: "Space" },
      { type: "click", identity: locator.identity },
      { type: "input", identity: locator.identity },
      { type: "change", identity: locator.identity },
    ],
  });
  return { input_kind: "trusted-keyboard", initial_focus: before.active, probe };
}

export async function tabToSettingsControl(input, cdp, locator, { maxSteps = 30 } = {}) {
  const start = (await input.snapshotProbe()).sequence;
  const observations = [];
  for (let steps = 0; steps <= maxSteps; steps += 1) {
    const observed = await cdp.evaluate(`(() => {
      const nodes = document.querySelectorAll(${JSON.stringify(locator.selector)});
      const target = nodes.length === 1 ? nodes[0] : null;
      const dialog = target?.closest('[role="dialog"][aria-labelledby="config-dialog-title"]');
      return { count: nodes.length, focused: Boolean(target && document.activeElement === target),
        available: Boolean(target && !target.disabled && !target.readOnly
          && !target.closest('[hidden], [inert], details:not([open])')),
        focus_in_dialog: Boolean(dialog?.contains(document.activeElement)) };
    })()`);
    observations.push(observed);
    if (observed.count !== 1 || !observed.available || !observed.focus_in_dialog) {
      throw productFailure("settings-tab-target-unavailable", "Settings keyboard navigation lost its available target or modal focus", { locator, steps, observations });
    }
    if (observed.focused) {
      const probe = steps === 0 ? null : assertTrustedProbeSequence(await input.snapshotProbe(start), {
        afterSequence: start, expected: Array.from({ length: steps }, () => [
          { type: "keydown", key: "Tab", code: "Tab" },
          { type: "keyup", key: "Tab", code: "Tab" },
        ]).flat(),
      });
      return { locator, steps, observations, probe };
    }
    if (steps < maxSteps) await input.pressKey("Tab");
  }
  throw new DesktopE2eError("harness", "settings-tab-target-unreachable", "Settings control was not reached through bounded keyboard navigation", { locator, observations });
}

async function trustedEscape(input, identity) {
  const start = (await input.snapshotProbe()).sequence;
  await input.pressKey("Escape");
  const snapshot = await input.snapshotProbe(start);
  const probe = assertTrustedProbeSequence(snapshot, {
    afterSequence: start,
    expected: [{ type: "keydown", identity, key: "Escape", code: "Escape" }],
  });
  return { probe, sequence: snapshot.sequence };
}

async function waitForCommands(probe, afterSequence, expected, label) {
  const observed = await waitForObservation({
    label,
    timeoutMs: 10_000,
    pollMs: 50,
    retrySampleErrors: false,
    sample: () => probe.snapshot(afterSequence),
    accept: (snapshot) => snapshot.calls.length >= expected.length,
  });
  return assertExactDesktopCommandSequence(observed.value, { afterSequence, expected });
}

async function assertNoCommandsStable(probe, afterSequence, minimumStableMs = 250) {
  const deadline = Date.now() + minimumStableMs;
  let latest;
  do {
    latest = await probe.snapshot(afterSequence);
    assertExactDesktopCommandSequence(latest, { afterSequence, expected: [] });
    await delay(50);
  } while (Date.now() < deadline);
  return latest;
}

function chooseDragDelta(screen) {
  const rightSpace = screen.avail_left + screen.avail_width - (screen.x + screen.outer_width);
  const bottomSpace = screen.avail_top + screen.avail_height - (screen.y + screen.outer_height);
  return {
    x: rightSpace >= 80 ? 64 : -64,
    y: bottomSpace >= 56 ? 36 : -36,
  };
}

async function settleGenerationResources(state, input, commandProbe, generation, primaryError) {
  const outcome = { generation, input: null, command_probe: null, failures: [] };
  try { outcome.input = await input.cleanup(); }
  catch (error) { outcome.failures.push({ owner: "webview-input", error: errorObservation(error) }); }
  try { outcome.command_probe = await commandProbe.remove(); }
  catch (error) { outcome.failures.push({ owner: "desktop-command-probe", error: errorObservation(error) }); }
  state.generationResources.push(outcome);
  if (outcome.failures.length > 0 && primaryError === null) {
    throw new DesktopE2eError(
      "harness",
      "settings-generation-resource-cleanup-failed",
      "Settings WebView input/command probes did not settle before the generation boundary",
      outcome,
    );
  }
  return outcome;
}

export function createSettingsPreferencesScenario() {
  return createPreferencesScenario({ id: "settings.preferences", nativeTitlebarDrag: true });
}

export function createSettingsPreferencesConfigScenario() {
  return createPreferencesScenario({ id: "settings.preferences-config", nativeTitlebarDrag: false });
}

function createPreferencesScenario({ id, nativeTitlebarDrag }) {
  const OWNER = `scenario:${id}`;
  const coverage = Object.freeze({
    settings_save_and_restart: "required",
    private_connection_target_changes: nativeTitlebarDrag ? "not_tested" : "required",
    native_titlebar_drag: nativeTitlebarDrag ? "required" : "not_tested",
    native_drag_note: nativeTitlebarDrag
      ? "Exact owned native titlebar drag is required before settings verification."
      : "native drag未確認（このscenarioの対象外）。settings.preferencesの代替合格にはしません。",
  });
  const state = {
    provider: null,
    acceptedLedger: null,
    quiesceOutcome: null,
    generationResources: [],
    drag: null,
  };
  return Object.freeze({
    id,
    coverage,
    productOracle: "pass",
    manualGate: "not_required",
    databaseRequired: true,
    requestGracefulExit,
    async prepare({ context, sink, phase }) {
      await sink.record("settings-preferences-coverage", coverage, { phase, owner: OWNER });
      state.provider = await startScriptedProvider({
        expectedPrompt: "settings-no-inference",
        catalogBasePaths: PRIVATE_CATALOG_PATHS,
      });
      await prepareDesktopFixture({
        context,
        sink,
        phase,
        owner: OWNER,
        configText: settingsPreferencesFixtureConfig(state.provider.baseUrl),
        sentinelName: "E2E_SETTINGS_PREFERENCES.txt",
        sentinelText: "moyAI Desktop E2E Preferences fixture.\n",
      });
      await sink.record("settings-catalog-only-fixture", state.provider.resourceObservation(), { phase, owner: OWNER });
    },
    async execute({ context, runtime, driver: firstCdp, host, sink }) {
      const provider = state.provider;
      if (provider === null) throw new Error("Settings scripted provider was not prepared");
      await acquireInteractiveShell({ context, driver: firstCdp, sink }, {
        evidenceOwner: OWNER,
        screenshotStem: "settings-shell-ready",
      });
      const firstInput = new WebviewInput(firstCdp, { probeId: "settings-preferences-g1" });
      const firstCommands = new DesktopCommandProbe(firstCdp, {
        probeId: "settings-preferences-g1",
        commands: [
          "start_window_drag",
          "save_provider_global",
          "reset_config_draft",
          "save_global_config",
          "close_overlay",
        ],
      });
      let firstSettled = false;
      let primaryError = null;
      let secondInput = null;
      let secondCommands = null;
      let secondSettled = false;
      try {
        await firstInput.installProbe();
        await firstCommands.install();
        const shellSurface = await observeSettingsPreferencesSurface(firstCdp);
        const shellReady = nativeTitlebarDrag ? shellReadyForSettingsDrag : shellReadyForPreferences;
        if (!shellReady(shellSurface, provider.requestLedger)) {
          throw productFailure("settings-shell-contract-mismatch", "Settings qualification shell was not error-free and idle", {
            surface: shellSurface,
            ledger: provider.requestLedger,
          });
        }
        const initialIdentity = selectedNavigationIdentity(shellSurface.projection);

        if (nativeTitlebarDrag) {
          const nativeOwner = {
            executionRoot: context.root,
            ownerPath: runtime.desktop_owner_path,
            expectedOwner: runtime.desktop_owner,
          };
          const nativeSnapshot = await snapshotOwnedTopLevelWindows(nativeOwner);
          const mainWindow = selectSingleOwnedRootWindow(nativeSnapshot, runtime.desktop_owner, {
            expectedClassName: TAURI_MAIN_WINDOW_CLASS,
          });
          const dragRect = shellSurface.titlebar.drag_rect;
          const dragDelta = chooseDragDelta(shellSurface.titlebar.screen);
          const dragCommandStart = (await firstCommands.snapshot()).sequence;
          const drag = await dragExactOwnedWindow({
            ...nativeOwner,
            candidate: mainWindow,
            clientOffsetX: Math.round(dragRect.left + Math.min(dragRect.width / 2, 160)),
            clientOffsetY: Math.round(dragRect.top + dragRect.height / 2),
            deltaX: dragDelta.x,
            deltaY: dragDelta.y,
          });
          state.drag = structuredClone(drag);
          if (!exactOwnedWindowDragObserved(drag)) {
            throw productFailure("settings-titlebar-drag-did-not-move-window", "trusted native titlebar drag did not move the exact Desktop window", drag);
          }
          const dragCommand = await waitForCommands(
            firstCommands,
            dragCommandStart,
            [{ command: "start_window_drag", args: {} }],
            "exact titlebar drag command",
          );
          const afterDrag = await observeSettingsPreferencesSurface(firstCdp);
          if (!shellReadyForSettingsDrag(afterDrag, provider.requestLedger)
            || !sameValue(selectedNavigationIdentity(afterDrag.projection), initialIdentity)) {
            throw productFailure("settings-titlebar-drag-state-drift", "titlebar drag changed the idle Desktop state", { before: shellSurface, after: afterDrag });
          }
          await sink.record("settings-titlebar-drag-acquired", {
            input_kind: "windows_sendinput_exact_hwnd",
            native_snapshot: nativeSnapshot,
            candidate: mainWindow,
            drag,
            command: dragCommand,
          }, { phase: "executing", owner: OWNER });
        }

        await trustedClick(firstInput, SHOW_SETTINGS);
        const providerOpened = await waitForProductStage({
          label: "Settings entry opened consolidated Preferences",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => preferencesReady(surface, ledger, {
            contextWindow: PROVIDER_CONTEXT_BEFORE,
            doclingEnabled: false,
            systemPrompt: "",
          })),
          code: "settings-entry-not-ready",
          message: "the Settings entry did not open consolidated Preferences in its exact offline state",
        });
        await trustedClick(firstInput, SETTINGS_PROVIDER);
        await waitForProductStage({
          label: "main provider Settings category focused",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => preferencesReady(surface, ledger, {
            contextWindow: PROVIDER_CONTEXT_BEFORE,
            doclingEnabled: false,
            systemPrompt: "",
          }) && surface?.active?.configKey === "model.base_url"),
          code: "settings-provider-category-not-focused",
          message: "Settings category navigation did not focus the canonical main provider editor",
        });
        const providerBefore = providerOpened.value.surface;
        const providerTarget = structuredClone(providerBefore.projection.config_target);
        const providerExpected = expectedGlobalSave(providerBefore, {
          "model.context_window": PROVIDER_CONTEXT_AFTER,
          "model.system_prompt": MAIN_SYSTEM_PROMPT_MARKER,
        });
        const providerCommandStart = (await firstCommands.snapshot()).sequence;
        const systemPromptNavigation = await tabToSettingsControl(firstInput, firstCdp, MAIN_SYSTEM_PROMPT);
        await sink.record("settings-system-prompt-navigation", systemPromptNavigation, { phase: "executing", owner: OWNER });
        const systemPromptTyping = await trustedTypeFocusedSettingsText(
          firstInput,
          MAIN_SYSTEM_PROMPT,
          MAIN_SYSTEM_PROMPT_MARKER,
        );
        await trustedClick(firstInput, SETTINGS_MODEL);
        await waitForProductStage({
          label: "model Settings category focused",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => networkStillZero(ledger)
            && errorFree(surface)
            && surface?.projection?.overlay === "config"
            && sameValue(surface?.projection?.config_target, providerTarget)
            && surface?.settings?.context?.value === PROVIDER_CONTEXT_BEFORE
            && surface?.settings?.system_prompt?.value === MAIN_SYSTEM_PROMPT_MARKER
            && surface?.settings?.dirty_badge_visible === true
            && surface?.settings?.save?.enabled === true
            && surface?.active?.configKey === "model.context_window"),
          code: "settings-model-category-not-focused",
          message: "Settings category navigation did not focus the canonical model editor",
        });
        await waitForSmallSettingsEditor({
          input: firstInput, cdp: firstCdp, provider, locator: PROVIDER_CONTEXT,
          label: "model editor fully visible from category navigation before Tab",
        });
        const contextNavigation = await tabToSettingsControl(firstInput, firstCdp, PROVIDER_CONTEXT);
        await sink.record("settings-context-navigation", contextNavigation, { phase: "executing", owner: OWNER });
        const providerTyping = await trustedReplaceFocusedSettingsDigits(firstInput, PROVIDER_CONTEXT, PROVIDER_CONTEXT_AFTER);
        const providerDirty = await waitForProductStage({
          label: "provider context edit ready to save",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => surface?.projection?.overlay === "config"
            && networkStillZero(ledger)
            && surface?.settings?.context?.value === PROVIDER_CONTEXT_AFTER
            && surface?.settings?.system_prompt?.value === MAIN_SYSTEM_PROMPT_MARKER
            && surface.settings.dirty_badge_visible === true
            && surface.settings.save.enabled === true
            && sameValue(surface.projection.config_target, providerTarget)),
          code: "settings-provider-edit-not-ready",
          message: "trusted provider context edit did not produce a saveable offline draft",
        });
        const dirtyNavigationValuesRetained = (surface) => surface?.projection?.overlay === "config"
          && sameValue(surface.projection.config_target, providerTarget)
          && fieldValue(surface.projection, "model.context_window") === PROVIDER_CONTEXT_BEFORE
          && surface.settings.context.value === PROVIDER_CONTEXT_AFTER
          && surface.settings.system_prompt.value === MAIN_SYSTEM_PROMPT_MARKER
          && surface.settings.dirty_badge_visible === true && surface.settings.save.enabled === true;
        await trustedClick(firstInput, SETTINGS_TOOLS);
        const dirtyToolsVisible = await waitForSmallSettingsEditor({
          input: firstInput, cdp: firstCdp, provider, locator: DOCLING_CHECKBOX, visualLocator: DOCLING_TOGGLE,
          label: "dirty model edit to Tools exposes Docling without Tab scrolling",
          predicate: dirtyNavigationValuesRetained,
        });
        const dirtyToolsScreenshot = await captureScenarioScreenshot({ cdp: firstCdp, sink, name: "settings-dirty-category-tools-visible", owner: OWNER });
        await trustedClick(firstInput, SETTINGS_MODEL);
        const dirtyModelVisible = await waitForSmallSettingsEditor({
          input: firstInput, cdp: firstCdp, provider, locator: PROVIDER_CONTEXT,
          label: "return to Model exposes unchanged dirty context without Tab scrolling",
          predicate: dirtyNavigationValuesRetained,
        });
        await sink.record("settings-dirty-category-navigation", {
          tools: dirtyToolsVisible.value, model: dirtyModelVisible.value,
          screenshot: dirtyToolsScreenshot,
          observation: "category clicks alone exposed the complete compact editors; no Tab or editor input intervened",
        }, { phase: "executing", owner: OWNER });
        await trustedClick(firstInput, SAVE_GLOBAL_CONFIG);
        const providerSaved = await waitForProductStage({
          label: "consolidated provider global save settled",
          timeoutMs: 30_000,
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => preferencesReady(surface, ledger, {
            contextWindow: PROVIDER_CONTEXT_AFTER,
            doclingEnabled: false,
          })
            && advancedConfigGeneration(surface.projection.config_target, providerTarget)),
          code: "settings-provider-save-did-not-settle",
          message: "consolidated Preferences did not persist the trusted provider context edit",
        });
        const providerCommand = await waitForCommands(firstCommands, providerCommandStart, [providerExpected], "consolidated provider global save command");
        const providerSavedScreenshot = await captureScenarioScreenshot({ cdp: firstCdp, sink, name: "settings-provider-saved", owner: OWNER });
        await sink.record("settings-provider-save-acquired", {
          typing: providerTyping,
          system_prompt_typing: systemPromptTyping,
          dirty: providerDirty.value.surface,
          saved: providerSaved.value.surface,
          command: providerCommand,
          provider_ledger: provider.requestLedger,
          screenshot: providerSavedScreenshot,
        }, { phase: "executing", owner: OWNER });
        const providerCloseStart = (await firstCommands.snapshot()).sequence;
        await trustedClick(firstInput, CLOSE_SETTINGS);
        await waitForProductStage({
          label: "consolidated provider Preferences clean close",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface) => surface?.projection?.overlay === "none" && surface?.visible_dialog_count === 0),
          code: "settings-provider-close-failed",
          message: "explicit Preferences close did not restore the shell",
        });
        await waitForCommands(firstCommands, providerCloseStart, [{ command: "close_overlay", args: {} }], "consolidated Preferences close command");

        await trustedClick(firstInput, SHOW_SETTINGS);
        const preferencesOpened = await waitForProductStage({
          label: "clean Preferences opened",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => preferencesReady(surface, ledger, {
            contextWindow: PROVIDER_CONTEXT_AFTER,
            doclingEnabled: false,
          })),
          code: "settings-preferences-not-ready",
          message: "Preferences did not open with the persisted provider edit and clean Docling state",
        });
        await trustedClick(firstInput, SETTINGS_TOOLS);
        await waitForProductStage({
          label: "Docling toggle visible after trusted Settings navigation",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface) => surface?.settings?.docling_label?.count === 1
            && surface.settings.docling_label.visible === true),
          code: "settings-docling-toggle-not-visible",
          message: "trusted Settings navigation did not expose the stable Docling toggle",
        });
        await waitForSmallSettingsEditor({
          input: firstInput, cdp: firstCdp, provider, locator: DOCLING_CHECKBOX, visualLocator: DOCLING_TOGGLE,
          label: "Docling editor fully visible from category navigation before Tab",
        });
        const dirtyTarget = structuredClone(preferencesOpened.value.surface.projection.config_target);
        const doclingDraftNavigation = await tabToSettingsControl(firstInput, firstCdp, DOCLING_CHECKBOX);
        const doclingDraftToggle = await trustedToggleFocusedSettingsCheckbox(firstInput, DOCLING_CHECKBOX);
        await sink.record("settings-docling-draft-toggle", { navigation: doclingDraftNavigation, toggle: doclingDraftToggle }, { phase: "executing", owner: OWNER });
        const dirty = await waitForProductStage({
          label: "dirty Docling Preferences",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => dirtyDoclingPreferencesReady(surface, ledger, dirtyTarget)),
          code: "settings-docling-draft-not-dirty",
          message: "trusted Docling toggle did not produce the exact dirty Preferences state",
        });

        const dirtyGuardStart = (await firstCommands.snapshot()).sequence;
        await trustedClick(firstInput, CLOSE_SETTINGS);
        const explicitGuard = await waitForProductStage({
          label: "dirty Preferences explicit close guard",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => dirtyCloseGuardReady(surface, ledger, dirtyTarget)),
          code: "settings-explicit-close-guard-missing",
          message: "explicit close did not guard the dirty Preferences draft",
        });
        await assertNoCommandsStable(firstCommands, dirtyGuardStart);
        const guardScreenshot = await captureScenarioScreenshot({ cdp: firstCdp, sink, name: "settings-dirty-close-guard", owner: OWNER });
        await trustedClick(firstInput, CANCEL_DIRTY_CLOSE);
        const cancelledGuard = await waitForProductStage({
          label: "dirty Preferences close cancellation",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => dirtyDoclingPreferencesReady(surface, ledger, dirtyTarget)
            && surface?.active?.action === "close-overlay"),
          code: "settings-close-cancel-lost-draft",
          message: "cancelling dirty close did not preserve the exact Preferences draft",
        });
        await assertNoCommandsStable(firstCommands, dirtyGuardStart);

        await trustedEscape(firstInput, CLOSE_SETTINGS.identity);
        const escapeGuard = await waitForProductStage({
          label: "dirty Preferences Escape guard",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => dirtyCloseGuardReady(surface, ledger, dirtyTarget)),
          code: "settings-escape-close-guard-missing",
          message: "Escape did not route through the dirty Preferences close guard",
        });
        await assertNoCommandsStable(firstCommands, dirtyGuardStart);
        const resetThenClose = expectedResetThenClose(escapeGuard.value.surface);
        await trustedClick(firstInput, CONFIRM_DISCARD_CLOSE);
        await waitForProductStage({
          label: "dirty Preferences discard and close",
          timeoutMs: 30_000,
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => settingsTriggerRestoredShellReady(surface, ledger)),
          code: "settings-discard-close-did-not-settle",
          message: "confirmed dirty discard did not reset then close Preferences and restore the Settings trigger focus",
        });
        const discardCommands = await waitForCommands(firstCommands, dirtyGuardStart, resetThenClose, "dirty Preferences reset then close commands");

        await trustedClick(firstInput, SHOW_SETTINGS);
        const reopenedClean = await waitForProductStage({
          label: "Preferences reopened after discard",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => preferencesReady(surface, ledger, {
            contextWindow: PROVIDER_CONTEXT_AFTER,
            doclingEnabled: false,
          })),
          code: "settings-discard-was-not-exact",
          message: "reopened Preferences retained a discarded Docling edit",
        });
        await trustedClick(firstInput, SETTINGS_TOOLS);
        await waitForProductStage({
          label: "Docling toggle visible for saved edit",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface) => surface?.settings?.docling_label?.visible === true),
          code: "settings-docling-toggle-not-visible-after-reopen",
          message: "Docling toggle was not actionable after reopening Preferences",
        });
        await waitForSmallSettingsEditor({
          input: firstInput, cdp: firstCdp, provider, locator: DOCLING_CHECKBOX, visualLocator: DOCLING_TOGGLE,
          label: "reopened Docling editor fully visible before Tab",
        });
        const globalSaveTarget = structuredClone(reopenedClean.value.surface.projection.config_target);
        const doclingSaveNavigation = await tabToSettingsControl(firstInput, firstCdp, DOCLING_CHECKBOX);
        const doclingSaveToggle = await trustedToggleFocusedSettingsCheckbox(firstInput, DOCLING_CHECKBOX);
        await sink.record("settings-docling-save-toggle", { navigation: doclingSaveNavigation, toggle: doclingSaveToggle }, { phase: "executing", owner: OWNER });
        const saveable = await waitForProductStage({
          label: "saveable Docling Preferences",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => dirtyDoclingPreferencesReady(surface, ledger, globalSaveTarget)),
          code: "settings-docling-second-edit-not-dirty",
          message: "second trusted Docling edit did not become saveable",
        });
        const globalExpected = expectedGlobalSave(saveable.value.surface);
        const globalCommandStart = (await firstCommands.snapshot()).sequence;
        await trustedClick(firstInput, SAVE_GLOBAL_CONFIG);
        const globalSaved = await waitForProductStage({
          label: "global Preferences save",
          timeoutMs: 30_000,
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => savedPreferencesReady(surface, ledger, globalSaveTarget)),
          code: "settings-global-save-did-not-settle",
          message: "global Save did not persist Docling while preserving the provider edit",
        });
        const globalCommand = await waitForCommands(firstCommands, globalCommandStart, [globalExpected], "global Preferences save command");
        await trustedClick(firstInput, SETTINGS_APPROVE);
        await waitForSmallSettingsEditor({
          input: firstInput, cdp: firstCdp, provider, locator: APPROVE_MODEL,
          label: "Approve category exposes its model editor before keyboard input",
        });
        const approveBefore = await observeSettingsPreferencesSurface(firstCdp);
        if (!approvePreferencesReady(approveBefore)) throw productFailure(
          "settings-approve-inheritance-mismatch", "Main and Docling saves implicitly configured Approve", approveBefore);
        const otherConnections = configValues(approveBefore.projection).filter(row => /^(model|side_chat)\./.test(row.key));
        const approveExpected = expectedGlobalSave(approveBefore, { "approve.model": APPROVE_MODEL_AFTER });
        const approveCommandStart = (await firstCommands.snapshot()).sequence;
        const approveNavigation = await tabToSettingsControl(firstInput, firstCdp, APPROVE_MODEL);
        const approveTyping = await trustedReplaceFocusedSettingsText(firstInput, APPROVE_MODEL, APPROVE_MODEL_AFTER);
        await waitForProductStage({
          label: "Approve independent model draft is ready",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision(surface => surface.settings.approve.fields.find(row => row.key === "approve.model")?.value === APPROVE_MODEL_AFTER
            && surface.settings.save.enabled && surface.settings.dirty_badge_visible
            && sameValue(surface.projection.config_target, approveBefore.projection.config_target)
            && surface.projection.approve_model_configured === false),
          code: "settings-approve-draft-not-ready", message: "Approve model input did not create the independent draft",
        });
        await trustedClick(firstInput, SAVE_GLOBAL_CONFIG);
        const approveSaved = await waitForProductStage({
          label: "Approve independent model save",
          timeoutMs: 30_000,
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => preferencesReady(surface, ledger, {
            contextWindow: PROVIDER_CONTEXT_AFTER, doclingEnabled: true,
            approveConfigured: true, approveModel: APPROVE_MODEL_AFTER,
          }) && advancedConfigGeneration(surface.projection.config_target, approveBefore.projection.config_target)
            && sameValue(configValues(surface.projection).filter(row => /^(model|side_chat)\./.test(row.key)), otherConnections)),
          code: "settings-approve-save-mismatch", message: "Approve save changed Main/Sub or failed to create the independent settings",
        });
        const approveCommand = await waitForCommands(firstCommands, approveCommandStart, [approveExpected], "independent Approve save command");
        const approveSnapshot = approveFields(approveSaved.value.surface.projection);
        await trustedClick(firstInput, SETTINGS_APPROVE);
        await waitForSmallSettingsEditor({ input: firstInput, cdp: firstCdp, provider, locator: APPROVE_MODEL,
          label: "Saved Approve model is visible for its screenshot" });
        const approveScreenshot = await captureScenarioScreenshot({ cdp: firstCdp, sink, name: "settings-approve-saved", owner: OWNER });
        await sink.record("settings-approve-save-acquired", { before: approveBefore, saved: approveSaved.value.surface,
          navigation: approveNavigation, typing: approveTyping, command: approveCommand, screenshot: approveScreenshot,
        }, { phase: "executing", owner: OWNER });

        await trustedClick(firstInput, SETTINGS_MODEL);
        await waitForSmallSettingsEditor({ input: firstInput, cdp: firstCdp, provider, locator: PROVIDER_CONTEXT,
          label: "Main context editor available for independence check" });
        await tabToSettingsControl(firstInput, firstCdp, PROVIDER_CONTEXT);
        const mainChangeStart = (await firstCommands.snapshot()).sequence;
        const mainChangeExpected = expectedGlobalSave(approveSaved.value.surface, { "model.context_window": PROVIDER_CONTEXT_AFTER_APPROVE });
        const mainTyping = await trustedReplaceFocusedSettingsDigits(firstInput, PROVIDER_CONTEXT, PROVIDER_CONTEXT_AFTER_APPROVE);
        await waitForProductStage({
          label: "Main context draft after independent Approve save",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision(surface => surface.settings.context.value === PROVIDER_CONTEXT_AFTER_APPROVE
            && surface.settings.save.enabled && sameValue(approveFields(surface.projection), approveSnapshot)),
          code: "settings-main-independence-draft-mismatch", message: "Main edit changed the saved Approve snapshot",
        });
        await trustedClick(firstInput, SAVE_GLOBAL_CONFIG);
        const independentSaved = await waitForProductStage({
          label: "Main save preserves independent Approve snapshot",
          timeoutMs: 30_000,
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface, ledger) => preferencesReady(surface, ledger, {
            contextWindow: PROVIDER_CONTEXT_AFTER_APPROVE, doclingEnabled: true, approveConfigured: true,
            approveModel: APPROVE_MODEL_AFTER, approveSnapshot,
          }) && advancedConfigGeneration(surface.projection.config_target, approveSaved.value.surface.projection.config_target)),
          code: "settings-main-save-changed-approve", message: "Main save did not retain the independent Approve settings",
        });
        const mainChangeCommand = await waitForCommands(firstCommands, mainChangeStart, [mainChangeExpected], "Main save after Approve configuration");
        await sink.record("settings-main-approve-independence", { saved: independentSaved.value.surface,
          typing: mainTyping, command: mainChangeCommand, approve_snapshot: approveSnapshot,
        }, { phase: "executing", owner: OWNER });
        const savedScreenshot = await captureScenarioScreenshot({ cdp: firstCdp, sink, name: "settings-preferences-saved", owner: OWNER });
        const cleanCloseStart = (await firstCommands.snapshot()).sequence;
        await trustedClick(firstInput, CLOSE_SETTINGS);
        await waitForProductStage({
          label: "clean Preferences explicit close",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(firstCdp), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface) => surface?.projection?.overlay === "none"
            && surface?.visible_dialog_count === 0
            && surface?.visible_backdrop_count === 0),
          code: "settings-clean-explicit-close-failed",
          message: "explicit close did not close clean Preferences exactly",
        });
        const cleanCloseCommand = await waitForCommands(firstCommands, cleanCloseStart, [{ command: "close_overlay", args: {} }], "clean Preferences close command");
        await sink.record("settings-preferences-first-generation", {
          explicit_guard: explicitGuard.value.surface,
          cancelled_guard: cancelledGuard.value.surface,
          escape_guard: escapeGuard.value.surface,
          discard_commands: discardCommands,
          global_saved: globalSaved.value.surface,
          global_command: globalCommand,
          clean_close_command: cleanCloseCommand,
          provider_ledger: provider.requestLedger,
          screenshots: { guard: guardScreenshot, saved: savedScreenshot },
        }, { phase: "executing", owner: OWNER });

        firstSettled = true;
        await settleGenerationResources(state, firstInput, firstCommands, 1, null);
        const beforeRestart = provider.requestLedger;
        const restarted = await host.restart({ context, scenario: this, sink, driver: firstCdp, phase: "executing" });
        await acquireInteractiveShell({ context, driver: restarted.driver, sink }, {
          evidenceOwner: OWNER,
          screenshotStem: "settings-restarted-shell-ready",
        });
        if (!sameValue(provider.requestLedger, beforeRestart)) {
          throw productFailure("settings-cold-start-network-request", "restart contacted the provider or enabled Docling implicitly", {
            ledger: provider.requestLedger,
          });
        }
        secondInput = new WebviewInput(restarted.driver, { probeId: "settings-preferences-g2" });
        secondCommands = new DesktopCommandProbe(restarted.driver, {
          probeId: "settings-preferences-g2",
          commands: ["close_overlay", "save_global_config"],
        });
        await secondInput.installProbe();
        await secondCommands.install();
        await trustedClick(secondInput, SHOW_SETTINGS);
        const stableDecision = createStablePreferencesDecision({ expectedContext: PROVIDER_CONTEXT_AFTER_APPROVE,
          expectedApproveConfigured: true, expectedApproveModel: APPROVE_MODEL_AFTER, expectedApproveSnapshot: approveSnapshot });
        const restored = await waitForProductStage({
          label: "persisted Preferences after exact Desktop restart",
          timeoutMs: 30_000,
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(restarted.driver), ledger: provider.requestLedger }),
          decide: stableDecision,
          code: "settings-restart-persistence-mismatch",
          message: "restart did not stably restore provider and Docling settings with only expected catalog reads",
        });
        await trustedClick(secondInput, SETTINGS_APPROVE);
        await waitForSmallSettingsEditor({ input: secondInput, cdp: restarted.driver, provider, locator: APPROVE_MODEL,
          label: "Restored Approve model is visible for its screenshot" });
        const restoredScreenshot = await captureScenarioScreenshot({ cdp: restarted.driver, sink, name: "settings-preferences-restored", owner: OWNER });
        const restoredCloseStart = (await secondCommands.snapshot()).sequence;
        await trustedClick(secondInput, CLOSE_SETTINGS);
        await waitForProductStage({
          label: "restored clean Preferences close",
          sample: async () => ({ surface: await observeSettingsPreferencesSurface(restarted.driver), ledger: provider.requestLedger }),
          decide: surfaceDecision((surface) => surface?.projection?.overlay === "none" && surface?.visible_dialog_count === 0),
          code: "settings-restored-close-failed",
          message: "restored clean Preferences did not close exactly",
        });
        const restoredCloseCommand = await waitForCommands(secondCommands, restoredCloseStart, [{ command: "close_overlay", args: {} }], "restored Preferences close command");
        if (!nativeTitlebarDrag) {
          await trustedClick(secondInput, SHOW_SETTINGS);
          await waitForProductStage({ label: "Preferences reopens for private connection changes",
            sample: async () => ({ surface: await observeSettingsPreferencesSurface(restarted.driver), ledger: provider.requestLedger }),
            decide: surfaceDecision(surface => surface.projection.overlay === "config" && !surface.settings.dirty_badge_visible),
            code: "settings-private-connection-not-open", message: "Preferences did not reopen for the connection regression" });
          const privateBaseline = await observeSettingsPreferencesSurface(restarted.driver);
          const apiReference = "MOYAI_E2E_UNUSED_API_KEY";
          const privateProof = [];
          for (const role of ["model", "side_chat"]) {
            const baseKey = `${role}.base_url`, apiKey = `${role}.api_key_env`;
            const originalUrl = fieldValue(privateBaseline.projection, baseKey), originalApi = fieldValue(privateBaseline.projection, apiKey);
            const category = role === "model" ? SETTINGS_PROVIDER : { selector: '[role="dialog"][aria-labelledby="config-dialog-title"] nav.settings-nav a[href="#settings-side-chat"]',
              identity: { tag: "A", href: "#settings-side-chat" } };
            for (const stage of privateConnectionRegressionStages({ baseUrl: provider.baseUrl, role, originalUrl, originalApi, apiReference })) {
              const before = await observeSettingsPreferencesSurface(restarted.driver);
              const overrides = { [baseKey]: stage.url, ...(stage.editApi ? { [apiKey]: stage.api } : {}) };
              const expected = expectedGlobalSave(before, overrides, { editedKeys: stage.editApi ? [apiKey] : [] });
              const commandStart = (await secondCommands.snapshot()).sequence;
              await trustedClick(secondInput, category);
              const edits = [];
              for (const [key, value] of [[baseKey, stage.url], ...(stage.editApi ? [[apiKey, stage.api]] : [])]) {
                const locator = { selector: `[role="dialog"][aria-labelledby="config-dialog-title"] input.settings-control[data-config-key=${JSON.stringify(key)}]`,
                  identity: { tag: "INPUT", configKey: key } };
                const navigation = await tabToSettingsControl(secondInput, restarted.driver, locator);
                const probeStart = (await secondInput.snapshotProbe()).sequence;
                await secondInput.keyDown("Control"); try { await secondInput.pressKey("a"); } finally { await secondInput.keyUp("Control"); }
                const typing = value === "" ? await secondInput.pressKey("Backspace") : await secondInput.insertText(locator, value);
                edits.push({ key, navigation, typing, probe: await secondInput.snapshotProbe(probeStart) });
              }
              await waitForProductStage({ label: `${role} ${stage.name} connection draft is saveable`,
                sample: async () => ({ surface: await observeSettingsPreferencesSurface(restarted.driver), ledger: provider.requestLedger }),
                decide: surfaceDecision(surface => surface.settings.save.enabled && surface.settings.dirty_badge_visible
                  && sameValue(surface.projection.config_target, before.projection.config_target)
                  && surface.settings.connection_fields.find(field => field.key === baseKey)?.value === stage.url),
                code: "settings-private-connection-draft-mismatch", message: "Trusted connection edits did not create the expected saveable draft" });
              await trustedClick(secondInput, SAVE_GLOBAL_CONFIG);
              const saved = await waitForProductStage({ label: `${role} ${stage.name} credential boundary persisted`, timeoutMs: 30_000,
                sample: async () => ({ surface: await observeSettingsPreferencesSurface(restarted.driver), ledger: provider.requestLedger }),
                decide: surfaceDecision((surface, ledger) => savedPrivateConnectionReady(surface, ledger, { role, baseUrl: stage.url, apiKeyEnv: stage.api,
                  baselineTarget: before.projection.config_target })),
                code: "settings-private-connection-save-mismatch", message: "Saved connection reused an unedited credential or dropped the explicit reference" });
              const command = await waitForCommands(secondCommands, commandStart, [expected], `${role} ${stage.name} exact sparse config command`);
              privateProof.push({ role, stage: stage.name, edits, command, saved_generation: saved.value.surface.projection.config_target.configGeneration,
                api_reference_present: fieldValue(saved.value.surface.projection, apiKey) === apiReference });
            }
          }
          const privateRestored = await observeSettingsPreferencesSurface(restarted.driver);
          if (!sameValue(configValues(privateRestored.projection), configValues(privateBaseline.projection)))
            throw productFailure("settings-private-connection-restore-mismatch", "Private connection regression did not restore the original saved settings", { before: privateBaseline, after: privateRestored });
          await sink.record("settings-private-connection-boundaries", { stages: privateProof, provider_ledger: provider.requestLedger,
            scope: "Actual Main/Sub Settings input and exact sparse Save commands, same-value explicit API reference reuse, URL-only credential clearing, and public GUI restoration; no model/catalog requests." }, { phase: "executing", owner: OWNER });
          const privateCloseStart = (await secondCommands.snapshot()).sequence;
          await trustedClick(secondInput, CLOSE_SETTINGS);
          await waitForCommands(secondCommands, privateCloseStart, [{ command: "close_overlay", args: {} }], "private connection regression clean close");
        }
        state.acceptedLedger = structuredClone(provider.requestLedger);
        await sink.record("settings-preferences-restored", {
          coverage,
          restart: restarted.restart,
          surface: restored.value.surface,
          stable_for_ms: SETTINGS_RESTORE_STABILITY_MS,
          accepted_provider_docling_ledger: state.acceptedLedger,
          close_command: restoredCloseCommand,
          screenshot: restoredScreenshot,
        }, { phase: "executing", owner: OWNER });
        secondSettled = true;
        await settleGenerationResources(state, secondInput, secondCommands, 2, null);
        return { acquisition: "pass", oracle: "pass", manual: "not_required" };
      } catch (error) {
        primaryError = error;
        throw error;
      } finally {
        if (!firstSettled) {
          firstSettled = true;
          try { await settleGenerationResources(state, firstInput, firstCommands, 1, primaryError); }
          catch (error) { if (primaryError === null) throw error; }
        }
        if (secondInput !== null && secondCommands !== null && !secondSettled) {
          secondSettled = true;
          try { await settleGenerationResources(state, secondInput, secondCommands, 2, primaryError); }
          catch (error) { if (primaryError === null) throw error; }
        }
      }
    },
    async quiesce({ inputs }) {
      if (state.quiesceOutcome !== null) return structuredClone(state.quiesceOutcome);
      state.quiesceOutcome = await quiesceProviderResource({
        provider: state.provider,
        acceptedLedger: state.acceptedLedger,
        inputs,
      });
      return structuredClone(state.quiesceOutcome);
    },
    async cleanup() {
      const resourcesPass = state.generationResources.every((resource) => resource.failures.length === 0);
      const dragPass = state.drag === null
        || (state.drag.button_release_verified === true && state.drag.cursor_restore_succeeded === true);
      const quiescePass = state.quiesceOutcome?.input === "pass";
      return {
        input: resourcesPass && dragPass && quiescePass ? "pass" : "fail",
        resources: [{
          kind: "settings-preferences-verification",
          coverage,
          generation_resources: state.generationResources,
          native_drag_release_verified: state.drag?.button_release_verified ?? null,
          native_cursor_restore_succeeded: state.drag?.cursor_restore_succeeded ?? null,
          quiesce_input: state.quiesceOutcome?.input ?? null,
        }],
      };
    },
  });
}
