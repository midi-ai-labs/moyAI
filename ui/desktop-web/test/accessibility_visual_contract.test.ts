import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { renderComposer, renderOverlay, renderTitlebar, synchronizeTitlebarMenuState } from "../src/render.ts";
import type { DesktopViewState } from "../src/types.ts";

function viewState(fields: Record<string, unknown>): DesktopViewState {
  return { status_message: "", config_draft: { external_owner_mutation_open: true }, ...fields } as unknown as DesktopViewState;
}

function elementWith(html: string, attribute: string, value: string): string {
  const match = html.match(new RegExp(`<[^>]+${attribute}="${value}"[^>]*>`));
  assert.ok(match, `expected an element with ${attribute}="${value}"`);
  return match[0];
}

test("titlebar menus expose popup ownership and the active expanded state", () => {
  const inactive = renderTitlebar(false, false, "none");
  const active = renderTitlebar(false, false, "view_menu");

  assert.match(inactive, /<nav class="titlebar-menu" aria-label="アプリケーションメニュー">/);
  for (const menu of ["file", "edit", "view", "help"]) {
    const trigger = elementWith(active, "id", `titlebar-${menu}-menu-trigger`);
    assert.match(trigger, new RegExp(`aria-haspopup="${menu === "view" ? "dialog" : "menu"}"`));
    assert.match(trigger, new RegExp(`aria-controls="titlebar-${menu}-menu"`));
    assert.match(trigger, new RegExp(`aria-expanded="${menu === "view"}"`));
  }
});

test("a preserved titlebar synchronizes every menu trigger after overlay changes", () => {
  const applicationCommands = new AttributeTarget();
  const triggers = new Map(
    ["file", "edit", "view", "help"].map((menu) => [
      `#titlebar-${menu}-menu-trigger`,
      new AttributeTarget({ "aria-expanded": menu === "file" ? "true" : "false" }),
    ]),
  );
  const titlebar = {
    querySelector(selector: string): AttributeTarget | null {
      if (selector === ".titlebar-menu") return applicationCommands;
      return triggers.get(selector) ?? null;
    },
  } as unknown as HTMLElement;

  synchronizeTitlebarMenuState(titlebar, "help_menu", true);
  assert.equal(triggers.get("#titlebar-file-menu-trigger")?.getAttribute("aria-expanded"), "false");
  assert.equal(triggers.get("#titlebar-edit-menu-trigger")?.getAttribute("aria-expanded"), "false");
  assert.equal(triggers.get("#titlebar-view-menu-trigger")?.getAttribute("aria-expanded"), "false");
  assert.equal(triggers.get("#titlebar-help-menu-trigger")?.getAttribute("aria-expanded"), "true");
  assert.equal(applicationCommands.hasAttribute("inert"), true);
  assert.equal(applicationCommands.getAttribute("aria-hidden"), "true");

  synchronizeTitlebarMenuState(titlebar, "none", false);
  for (const trigger of triggers.values()) {
    assert.equal(trigger.getAttribute("aria-expanded"), "false");
  }
  assert.equal(applicationCommands.hasAttribute("inert"), false);
  assert.equal(applicationCommands.hasAttribute("aria-hidden"), false);
});

test("rendered titlebar popover has a stable id and accessible menu name", () => {
  const html = renderOverlay(viewState({ overlay: "help_menu" }));
  const menu = elementWith(html, "id", "titlebar-help-menu");

  assert.match(menu, /role="menu"/);
  assert.match(menu, /aria-label="ヘルプメニュー"/);
  assert.match(menu, /aria-labelledby="titlebar-help-menu-trigger"/);
  assert.match(html, /<button data-action="show-shortcuts" data-titlebar-menu-action tabindex="0" role="menuitem">/);
  assert.match(html, /<button data-action="show-about" data-titlebar-menu-action tabindex="-1" role="menuitem">/);
});

test("the mixed-widget View popover is a dialog with ordinary actions and a native range", () => {
  const html = renderOverlay(viewState({
    overlay: "view_menu",
    window_opacity_percent: 85,
  }));
  const popup = elementWith(html, "id", "titlebar-view-menu");

  assert.match(popup, /role="dialog"/);
  assert.match(popup, /aria-label="表示メニュー"/);
  assert.doesNotMatch(html, /data-titlebar-menu-action[^>]*role="menuitem"/);
  assert.match(html, /<button data-action="refresh" data-titlebar-menu-action>/);
  assert.match(html, /<button data-action="show-provider" data-titlebar-menu-action>/);
  assert.match(html, /<button data-action="show-config" data-titlebar-menu-action>/);
  assert.match(html, /<button data-action="show-hub" data-titlebar-menu-action>/);
  assert.match(html, /<button data-action="show-mcp-history" data-titlebar-menu-action>/);
  assert.doesNotMatch(html, /data-action="show-mcp-publish"/);
  const viewActions = Array.from(html.matchAll(/<button[^>]*data-titlebar-menu-action[^>]*>/g), (match) => match[0]);
  assert.match(html, /<button data-action="show-shared-work" data-titlebar-menu-action>/);
  assert.equal(viewActions.length, 6);
  for (const action of viewActions) assert.doesNotMatch(action, /tabindex=/);
  assert.match(html, /<input id="opacity-input" type="range"[^>]*aria-valuetext="85%"/);
  const tabOrder = ["data-action=\"refresh\"", "data-action=\"show-provider\"", "data-action=\"show-config\"", "id=\"opacity-input\""]
    .map((marker) => html.indexOf(marker));
  assert.ok(tabOrder.every((position) => position >= 0));
  assert.deepEqual(tabOrder, [...tabOrder].sort((left, right) => left - right));
});

test("view opacity and workspace path controls are bound to visible labels", () => {
  const viewMenu = renderOverlay(viewState({
    overlay: "view_menu",
    window_opacity_percent: 85,
  }));
  const workspace = renderOverlay(viewState({
    overlay: "workspace",
    workspace_input: "C:/workspace",
  }));

  assert.match(viewMenu, /<label class="field-label" for="opacity-input">ウィンドウ透過率<\/label>/);
  assert.match(viewMenu, /<input id="opacity-input" type="range"/);
  assert.match(workspace, /<label class="field-label" for="workspace-input">パス<\/label>/);
  assert.match(workspace, /<input id="workspace-input"/);
});

test("provider connection profile and prompt review controls expose accessible field names", () => {
  const provider = renderOverlay(viewState({
    overlay: "provider",
    provider_selected_model_summary: [],
    provider_status: { kind: "idle", title: "待機中", hint: "", details: "" },
    startup: { initial_setup_required: false, action_overlay: "none" },
    provider_base_url: "http://127.0.0.1:1234",
    provider_profile: "openai_compatible",
    provider_api_key_env: "",
    provider_effective_base_url: "http://127.0.0.1:1234",
    provider_effective_profile: "openai_compatible",
    provider_effective_api_key_env: "",
    provider_catalog_base_url: null,
    provider_catalog_profile: null,
    provider_catalog_api_key_env: null,
    provider_context_window: "32768",
    provider_max_output_tokens: "4096",
    provider_loading: false,
    provider_apply_enabled: false,
    provider_models: [],
    provider_model_ids: [],
    provider_selected_index: -1,
    config_draft: { external_owner_mutation_open: true },
  }));
  const review = renderOverlay(viewState({
    overlay: "prompt_review",
    review_raw_text: "原文",
    review_draft_text: "推敲文",
    review_status_text: "",
    send_raw_enabled: true,
    send_enhanced_enabled: true,
  }));

  assert.match(provider, /<label class="field-label" for="provider-profile">接続方式<\/label>/);
  assert.match(provider, /<select id="provider-profile" aria-describedby="provider-profile-help">/);
  assert.match(provider, /<label class="field-label" for="provider-api-key-env">APIキーの環境変数名（任意）<\/label>/);
  assert.match(review, /<label class="sr-only" for="review-draft">推敲文<\/label>/);
  assert.match(review, /<textarea id="review-draft">推敲文<\/textarea>/);
});

test("composer and overlay text entry controls have stable explicit labels", () => {
  const composer = renderComposer(viewState({
    selected_project_index: -1,
    composer_submit_mode: "blocked",
    navigation_loading: false,
    busy: false,
    draft_prompt: "",
    image_input: "",
    image_input_enabled: true,
    attached_images: [],
    enhance_enabled: false,
    can_submit: false,
    workspace_path: "C:/workspace",
    run_target: {
      workspacePath: "C:/workspace",
      sessionId: null,
      runtimeOwnerToken: "idle:0",
      permissionConfirmationId: null,
      expectedState: { kind: "idle", latestTurnId: null, admissionRevision: "0" },
    },
    token_meter_label: "",
  }));
  const workspace = renderOverlay(viewState({
    overlay: "workspace",
    workspace_input: "C:/workspace",
  }));
  const review = renderOverlay(viewState({
    overlay: "prompt_review",
    review_raw_text: "原文",
    review_draft_text: "推敲文",
    review_status_text: "",
    send_raw_enabled: true,
    send_enhanced_enabled: true,
  }));
  const palette = renderOverlay(viewState({
    overlay: "command_palette",
    local_search_text: "__no_matching_action__",
    local_search_results_text: "",
    command_rows: [],
    session_rows: [],
    config_draft: { dirty: false },
  }));

  assert.match(composer, /<label class="sr-only" for="prompt">moyAIへの依頼<\/label>/);
  assert.match(composer, /<textarea id="prompt"/);
  assert.match(workspace, /<label class="field-label" for="workspace-input">パス<\/label>/);
  assert.match(workspace, /<input id="workspace-input"/);
  assert.match(review, /<label class="sr-only" for="review-draft">推敲文<\/label>/);
  assert.match(review, /<textarea id="review-draft"/);
  assert.match(palette, /<label class="sr-only" for="local-search">操作、チャット、コマンドを検索<\/label>/);
  assert.match(palette, /<input id="local-search"/);
});

test("palette command candidates match the query and retain their original mutation indices", () => {
  const rows = [
    { name: "build-local", path: "C:/fixture/commands/build.md" },
    { name: "review-local", path: "C:/fixture/資料/review.md" },
  ];
  const palette = (query: string, results = "") => renderOverlay(viewState({
    overlay: "command_palette", local_search_text: query, local_search_results_text: results,
    command_rows: rows, session_rows: [], config_draft: { dirty: false },
  }));
  const byName = palette(" REVIEW-LOCAL ");
  assert.doesNotMatch(byName, /<span>\/build-local<\/span>/);
  assert.match(byName, /data-action="insert-command" data-index="1"/);
  assert.match(byName, /<span>\/review-local<\/span>/);
  assert.doesNotMatch(byName, /一致する項目はありません/);
  const byPath = palette("資料");
  assert.doesNotMatch(byPath, /<span>\/build-local<\/span>/);
  assert.match(byPath, /data-action="insert-command" data-index="1"/);
  const noMatch = palette("no-matching-command-99283");
  assert.doesNotMatch(noMatch, /data-action="insert-command"/);
  assert.match(noMatch, /一致する項目はありません/);
  const builtIn = palette("show-workspace-picker");
  assert.match(builtIn, /data-action="show-workspace-picker"/);
  assert.doesNotMatch(builtIn, /一致する項目はありません/);
  assert.match(palette("報告", "履歴: 調査報告"), /履歴: 調査報告/);
  assert.doesNotMatch(palette("報告", "履歴: 調査報告"), /一致する項目はありません/);
  assert.deepEqual(rows.map(row => row.name), ["build-local", "review-local"]);
});

// Rendered motion, shapes, wrapping, focus rings and the narrow layout are
// measured in the real window by the visual.layout-contract GUI scenario.
// Contrast stays here because it follows from the colour tokens alone.
test("quiet text meets normal-text contrast against the window background", () => {
  const css = readFileSync(new URL("../src/styles.css", import.meta.url), "utf8");
  const quiet = css.match(/--quiet:\s*(#[0-9a-f]{6})/i)?.[1];
  const background = css.match(/--bg:\s*(#[0-9a-f]{6})/i)?.[1];
  assert.ok(quiet);
  assert.ok(background);
  assert.ok(contrastRatio(quiet, background) >= 4.5);
});

test("initial setup primary action meets normal-text contrast", () => {
  const css = readFileSync(new URL("../src/styles.css", import.meta.url), "utf8");
  const rule = css.match(
    /\.settings-header-actions button\.setup-primary-action,\s*\.split-actions button\.setup-primary-action\s*\{([^}]*)\}/,
  )?.[1];
  assert.ok(rule);
  const background = rule.match(/background:\s*(#[0-9a-f]{6})/i)?.[1];
  const foreground = rule.match(/(?:^|\n)\s*color:\s*(#[0-9a-f]{6})/i)?.[1];
  assert.ok(background);
  assert.ok(foreground);
  assert.ok(contrastRatio(foreground, background) >= 4.5);
});

function contrastRatio(foreground: string, background: string): number {
  const foregroundLuminance = relativeLuminance(foreground);
  const backgroundLuminance = relativeLuminance(background);
  return (Math.max(foregroundLuminance, backgroundLuminance) + 0.05)
    / (Math.min(foregroundLuminance, backgroundLuminance) + 0.05);
}

function relativeLuminance(hex: string): number {
  const channels = [1, 3, 5].map((offset) => Number.parseInt(hex.slice(offset, offset + 2), 16) / 255);
  const [red, green, blue] = channels.map((channel) =>
    channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4
  );
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
}

class AttributeTarget {
  private readonly attributes = new Map<string, string>();

  constructor(attributes: Record<string, string> = {}) {
    for (const [name, value] of Object.entries(attributes)) this.attributes.set(name, value);
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, value);
  }

  removeAttribute(name: string): void {
    this.attributes.delete(name);
  }

  toggleAttribute(name: string, force: boolean): boolean {
    if (force) this.attributes.set(name, "");
    else this.attributes.delete(name);
    return force;
  }

  hasAttribute(name: string): boolean {
    return this.attributes.has(name);
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }
}
