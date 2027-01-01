import { isDeepStrictEqual } from "node:util";

// The URL is a PowerShell comment. It selects the network review path without
// opening a connection. No fixture requests elevation or accepts arbitrary work.
export const REVIEW_MARKER = " # https://review.invalid/";
export const childWrite = {
  command: "[System.IO.File]::AppendAllText((Join-Path (Get-Location) 'approved-marker.txt'), 'approved')" + REVIEW_MARKER,
};

export function sharedGuardianReply(request, allowed) {
  const { messages, tools, tool_choice } = request;
  if (!messages.some(m => m.role === "system" && String(m.content).includes("independent permission guardian"))) return null;
  if (messages.length !== 2 || messages[0].role !== "system" || messages[1].role !== "user"
    || (tools != null && (!Array.isArray(tools) || tools.length)) || tool_choice != null) {
    throw new Error("Shared permission review must be separate from the task and tools");
  }
  const { tool_request: tool, execution_facts: facts, action_evidence: evidence } = JSON.parse(messages[1].content);
  if (!allowed(tool) || evidence?.arguments?.at(-1) !== tool.arguments.command
    || facts?.access !== "shell" || facts.outside_workspace !== false
    || facts.process_sandbox_after_approval !== "workspace_write"
    || !facts.risks.includes("network") || !facts.risks.includes("external_connection")) {
    throw new Error("Unexpected shared permission request");
  }
  const content = JSON.stringify({ risk_level: "high", rationale: "試験用の操作を見送ります。" });
  return { delta: { role: "assistant", content }, finish: "stop" };
}

export function matchesAction(tool, name, args) {
  return isDeepStrictEqual(tool, { tool_name: name, arguments: args });
}

// The third attempt can only be successful after the originating PC decides.
// Use distinct call IDs and refuse old, missing or out-of-order receipts.
export function sharedApprovalStep(messages, id, name, args) {
  const receipts = messages.filter(m => m.role === "tool" && (m.tool_call_id === id || m.tool_call_id?.startsWith(id + "-")));
  const reasons = ["外部との通信を伴う操作です。", "同じ操作は確認済みか、確認中です。"];
  for (const [i, receipt] of receipts.entries()) {
    if (i >= 3 || receipt.tool_call_id !== `${id}-${i + 1}`) throw new Error("Unexpected shared approval receipt order");
    const text = receipt.content;
    if (i < 2) {
      if (!text.includes(reasons[i]) || !text.includes("この操作は実行していません。")
        || text.includes("Exit code:") || text.includes("process_id")) throw new Error("Shared action was not deferred");
    } else if (name === "shell_start") {
      const result = JSON.parse(text);
      if (!result.process_id || !["starting", "running"].includes(result.state)) throw new Error("No active shared process");
    } else if (!text.split(/\r?\n/u).includes(`Command: ${args.command}`) || !text.split(/\r?\n/u).includes("Exit code: 0")) {
      throw new Error("No successful shared shell effect");
    }
  }
  if (receipts.length === 3) return null;
  const call = { index: 0, id: `${id}-${receipts.length + 1}`, type: "function", function: { name, arguments: JSON.stringify(args) } };
  return { delta: { role: "assistant", tool_calls: [call] }, finish: "tool_calls" };
}
