import type { McpHistoryRow } from "../src/mcp_history_state.ts";
import { actionContext } from "./action_context_fixture.ts";
import { desktopState } from "./desktop_state_fixture.ts";

export function historyRow(overrides: Partial<McpHistoryRow> = {}): McpHistoryRow {
  return { id: "ref-a", direction: "instruction", created_at_ms: 1_700_000_000_000, updated_at_ms: null,
    title: "WinBのCPU使用率", peer_label: "WinB", target_label: "temp", state: "running", stop_status: "none",
    session_id: "chat-a", job_id: "job-b", profile_id: "profile-b", root_task_id: "chat-a", device_path: ["WinA", "WinB"],
    can_stop: true, state_source: "last_observed", result_received: false, ...overrides };
}

function fixture() {
  const view = desktopState({ overlay: "mcp_history" });
  const calls: { name: string; args: Record<string, unknown> }[] = [];
  const context = actionContext(view);
  context.mutate = async name => { calls.push({ name, args: {} }); view.overlay = "mcp_history"; };
  return { local: context.uiState.mcpHistory, view, context, calls };
}

export async function withHistory(invoke: (name: string, args: Record<string, unknown>) => Promise<unknown>, run: (context: ReturnType<typeof fixture>) => Promise<void>) {
  const value = fixture();
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: { invoke: async (name: string, args: Record<string, unknown>) => { value.calls.push({ name, args }); return invoke(name, args); } } } });
  try { await run(value); }
  finally { if (previous) Object.defineProperty(globalThis, "window", previous); else delete (globalThis as Record<string, unknown>).window; }
}
