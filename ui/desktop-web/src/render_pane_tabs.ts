import { escapeHtml } from "./utils.ts";
import type { FileViewPresentation } from "./file_view_state.ts";

export interface PaneTabsPresentation {
  readonly fileView: FileViewPresentation;
  readonly paneTabs: { readonly sideChat: boolean; readonly agents: boolean };
}

export type PaneTabKind = "output" | "agents" | "side_chat" | "file";

function fileLabel(path: string): string {
  return path.split("/").filter(Boolean).at(-1) ?? path;
}

function tab(options: {
  active: boolean;
  label: string;
  action: string;
  value?: string;
  title?: string;
  focusKey?: string;
  close?: { action: string; value: string; label: string };
  disabled?: boolean;
}): string {
  const value = options.value === undefined ? "" : ` data-value="${escapeHtml(options.value)}"`;
  const title = options.title ? ` title="${escapeHtml(options.title)}"` : "";
  const focusKey = options.focusKey ? ` data-focus-key="${options.focusKey}"` : "";
  const disabled = options.disabled ? ' disabled aria-disabled="true"' : "";
  const close = options.close
    ? `<button type="button" class="pane-tab-close" data-action="${options.close.action}" data-value="${escapeHtml(options.close.value)}" title="${escapeHtml(options.close.label)}" aria-label="${escapeHtml(options.close.label)}">×</button>`
    : "";
  return `
      <span class="pane-tab${options.active ? " active" : ""}">
        <button type="button" role="tab" aria-selected="${options.active}" data-action="${options.action}"${value}${title}${focusKey}${disabled}>${escapeHtml(options.label)}</button>${close}
      </span>`;
}

/**
 * The right pane's tab strip: Output, then Sub Agents and Side Chat once
 * opened, then each open file. Hidden while only Output is available.
 */
export function renderPaneTabs(
  tabs: PaneTabsPresentation,
  active: PaneTabKind,
  options: { readonly sideChatAvailable?: boolean } = {},
): string {
  const { fileView } = tabs;
  // The pane being shown always has its tab, so Output stays reachable.
  const agentsOpen = tabs.paneTabs.agents || active === "agents";
  const sideChatOpen = tabs.paneTabs.sideChat || active === "side_chat";
  if (!agentsOpen && !sideChatOpen && fileView.tabs.length === 0) return "";
  const items = [tab({ active: active === "output", label: "出力", action: "show-output-pane" })];
  if (agentsOpen) {
    items.push(tab({
      active: active === "agents",
      label: "サブエージェント",
      action: "show-agent-pane",
      value: "",
      focusKey: "agents-pane-tab",
      close: { action: "close-pane-tab", value: "agents", label: "サブエージェントのタブを閉じる" },
    }));
  }
  if (sideChatOpen) {
    items.push(tab({
      active: active === "side_chat",
      label: "サイドチャット",
      action: "show-side-chat-pane",
      disabled: options.sideChatAvailable === false,
      close: { action: "close-pane-tab", value: "side_chat", label: "サイドチャットのタブを閉じる（会話と下書きは残ります）" },
    }));
  }
  for (const file of fileView.tabs) {
    const label = fileLabel(file.path);
    items.push(tab({
      active: active === "file" && file.path === fileView.activePath,
      label,
      action: "select-file-tab",
      value: file.path,
      title: file.path,
      close: { action: "close-file-tab", value: file.path, label: `${label} を閉じる` },
    }));
  }
  return `
    <div class="pane-tabs" role="tablist" aria-label="右側の表示">
      ${items.join("")}
    </div>`;
}
