// Deterministic harness qualification only. This never generates the acceptance
// application and must not count as live placement or application evidence.
export const CONTROL_PROMPT = "隔離された4端末の制御経路を確認してください。これは固定応答による試験であり、アプリ開発の受入試験ではありません。";
import { matchesAction, REVIEW_MARKER, sharedApprovalStep, sharedGuardianReply } from "./shared_approval.mjs";

export const KEEPALIVE_COMMAND = "Write-Output 'four-device controlled service'; Start-Sleep -Seconds 600" + REVIEW_MARKER;
export const INDEPENDENT_COMMAND = "Write-Output 'four-device independent inspection'" + REVIEW_MARKER;
const preview = { command: KEEPALIVE_COMMAND, retain_after_turn: true, timeout_ms: 600000 };
const inspection = { command: INDEPENDENT_COMMAND };
export function controlReply(request, environments) {
  const guardian = sharedGuardianReply(request, tool =>
    matchesAction(tool, "shell_start", preview) || matchesAction(tool, "shell", inspection));
  if (guardian) return guardian;
  const messages = request.messages;
  const users = JSON.stringify(messages.filter(row => row.role === "user"));
  const done = id => messages.some(row => row.role === "tool" && row.tool_call_id === id);
  const call = (id, name, args) => ({ delta: { role: "assistant", tool_calls: [{ index: 0, id, type: "function", function: { name, arguments: JSON.stringify(args) } }] }, finish: "tool_calls" });
  const answer = text => ({ delta: { role: "assistant", content: text }, finish: "stop" });
  if (users.includes("ファイルやサービスは変更しないでください")) {
    return sharedApprovalStep(messages, "independent-inspection", "shell", inspection)
      ?? answer("定義を確認しました。UI/API、Worker、DBが別環境で実行されるプロジェクトです。");
  }
  if (users.includes("four-device-child:")) {
    return sharedApprovalStep(messages, "controlled-service", "shell_start", preview)
      ?? answer("この環境の制御試験用プロセスを保持しました。");
  }
  for (const role of ["worker", "database"]) {
    if (!environments[role]?.environment_id) throw new Error("Control fixture has no GUI-prepared environments");
    if (!done(`delegate-${role}`)) return call(`delegate-${role}`, "shared_delegate", { environment_id: environments[role].environment_id, title: `${role}の制御確認`, prompt: `four-device-child:${role} 隔離試験用の保持プロセスを起動してください。` });
  }
  return sharedApprovalStep(messages, "controlled-service", "shell_start", preview)
    ?? answer("3環境の制御試験用プロセスを保持しました。これはアプリ受入結果ではありません。");
}
