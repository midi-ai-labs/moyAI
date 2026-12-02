import type { DesktopWebState } from "./types.ts";

/** Wire shape of Rust `DesktopFileView` (src/desktop/file_view.rs). */
export interface DesktopFileView {
  path: string;
  status: "text" | "binary" | "too_large" | "missing" | "unavailable";
  message: string;
  text: string | null;
  encoding: string | null;
  size_bytes: number | null;
  changes: DesktopFileViewChange[];
  changed_after_latest_change: boolean;
  omitted_change_count: number;
}

export interface DesktopFileViewChange {
  kind: "add" | "update" | "delete" | "move";
  action: string;
  created_at_ms: number;
  diff_text: string;
  diff_truncated: boolean;
}

export type FileViewMode = "content" | "changes";

export interface FileViewTab {
  path: string;
  mode: FileViewMode;
  status: "loading" | "ready" | "error";
  /** Kept while a reload is in flight so the tab does not flash empty. */
  view: DesktopFileView | null;
  error: string;
  generation: number;
}

/** Open file tabs of one chat. Owned by TypeScript; Rust only answers reads. */
export interface FileViewUiState {
  ownerIdentity: string;
  tabs: FileViewTab[];
  activePath: string | null;
  nextGeneration: number;
}

export interface FileViewExpectedTarget {
  readonly workspacePath: string;
  readonly sessionId: string | null;
}

export interface FileViewRequest {
  readonly path: string;
  readonly generation: number;
  readonly ownerIdentity: string;
  readonly expectedTarget: FileViewExpectedTarget;
}

export interface FileViewPresentation {
  readonly tabs: readonly FileViewTab[];
  readonly activePath: string | null;
}

/** Older tabs close first when more files are opened. */
export const MAX_FILE_VIEW_TABS = 8;

export function createFileViewUiState(): FileViewUiState {
  return { ownerIdentity: "", tabs: [], activePath: null, nextGeneration: 1 };
}

type FileViewOwnerState = Pick<DesktopWebState, "workspace_path" | "draft_target">;

export function fileViewOwnerIdentity(state: FileViewOwnerState): string {
  return `${state.workspace_path}\u0000${state.draft_target.sessionId ?? ""}`;
}

/** Normalizes a displayed path into the tab identity sent to Rust. */
export function normalizeFileViewPath(path: string): string {
  let normalized = path.trim().replace(/\\/g, "/");
  while (normalized.startsWith("./")) normalized = normalized.slice(2);
  return normalized;
}

/**
 * Closes every tab when the workspace or chat changes. Tabs show one chat's
 * changes, so they never follow the user into another chat. Returns true when
 * tabs were closed.
 */
export function reconcileFileViewOwner(fileView: FileViewUiState, state: FileViewOwnerState): boolean {
  const owner = fileViewOwnerIdentity(state);
  if (fileView.ownerIdentity === owner) return false;
  const hadTabs = fileView.tabs.length > 0;
  fileView.ownerIdentity = owner;
  fileView.tabs = [];
  fileView.activePath = null;
  return hadTabs;
}

export function beginFileViewLoad(
  fileView: FileViewUiState,
  state: FileViewOwnerState,
  requestedPath: string,
  mode: FileViewMode | null,
): FileViewRequest | null {
  const path = normalizeFileViewPath(requestedPath);
  if (!path) return null;
  reconcileFileViewOwner(fileView, state);
  const generation = fileView.nextGeneration++;
  const existing = fileView.tabs.find((tab) => tab.path === path);
  if (existing) {
    existing.status = "loading";
    existing.error = "";
    existing.generation = generation;
    if (mode) existing.mode = mode;
  } else {
    fileView.tabs.push({ path, mode: mode ?? "content", status: "loading", view: null, error: "", generation });
    while (fileView.tabs.length > MAX_FILE_VIEW_TABS) {
      const oldest = fileView.tabs.findIndex((tab) => tab.path !== path);
      fileView.tabs.splice(oldest, 1);
    }
  }
  fileView.activePath = path;
  return Object.freeze({
    path,
    generation,
    ownerIdentity: fileView.ownerIdentity,
    expectedTarget: Object.freeze({
      workspacePath: state.workspace_path,
      sessionId: state.draft_target.sessionId,
    }),
  });
}

function currentTab(fileView: FileViewUiState, request: FileViewRequest): FileViewTab | null {
  if (fileView.ownerIdentity !== request.ownerIdentity) return null;
  const tab = fileView.tabs.find((candidate) => candidate.path === request.path);
  return tab && tab.generation === request.generation ? tab : null;
}

/** Accepts the answer only for the same chat, tab, and latest request. */
export function finishFileViewLoad(
  fileView: FileViewUiState,
  request: FileViewRequest,
  view: DesktopFileView,
): boolean {
  const tab = currentTab(fileView, request);
  if (!tab) return false;
  if (normalizeFileViewPath(view.path) !== request.path) {
    tab.status = "error";
    tab.error = "読み込んだファイルが、開こうとしたファイルと一致しませんでした。";
    return true;
  }
  tab.status = "ready";
  tab.view = view;
  tab.error = "";
  return true;
}

export function failFileViewLoad(
  fileView: FileViewUiState,
  request: FileViewRequest,
  message: string,
): boolean {
  const tab = currentTab(fileView, request);
  if (!tab) return false;
  tab.status = "error";
  tab.error = message;
  return true;
}

/** Returns the tab to show next, or null when no file tab is left. */
export function closeFileViewTab(fileView: FileViewUiState, path: string): string | null {
  const index = fileView.tabs.findIndex((tab) => tab.path === path);
  if (index < 0) return fileView.activePath;
  fileView.tabs.splice(index, 1);
  if (fileView.activePath === path) {
    fileView.activePath = fileView.tabs[Math.min(index, fileView.tabs.length - 1)]?.path ?? null;
  }
  return fileView.activePath;
}

export function selectFileViewTab(fileView: FileViewUiState, path: string): boolean {
  if (!fileView.tabs.some((tab) => tab.path === path)) return false;
  fileView.activePath = path;
  return true;
}

export function setFileViewMode(fileView: FileViewUiState, path: string, mode: FileViewMode): boolean {
  const tab = fileView.tabs.find((candidate) => candidate.path === path);
  if (!tab || tab.mode === mode) return false;
  tab.mode = mode;
  return true;
}

export function fileViewPresentation(fileView: FileViewUiState): FileViewPresentation {
  return {
    tabs: fileView.tabs.map((tab) => ({ ...tab })),
    activePath: fileView.activePath,
  };
}
