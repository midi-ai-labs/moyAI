import { createServer } from "node:http";
import { childWrite, sharedApprovalStep } from "../fixtures/shared_approval.mjs";
import { onboardingGuardianReply, onboardingImplementationReply } from "../fixtures/onboarding_implementation.mjs";

export async function startSharedWorkflowProvider({ reply } = {}) {
  const requests = [], failures = [], sockets = new Set();
  let release;
  const childGate = new Promise(resolve => { release = resolve; });
  let releaseStoppedRequest;
  const stoppedRequestGate = new Promise(resolve => { releaseStoppedRequest = resolve; });
  const server = createServer(async (req, res) => {
    try {
      if (req.url === "/v1/models") { res.setHeader("Content-Type", "application/json"); res.end(JSON.stringify({ data: [{ id: "shared-workflow" }] })); return; }
      if (req.url !== "/v1/chat/completions" || req.method !== "POST") throw new Error("Unexpected provider route");
      const chunks = []; let length = 0;
      for await (const bytes of req) { length += bytes.length; if (length > 4 * 1024 * 1024) throw new Error("Provider fixture request bound"); chunks.push(bytes); }
      const request = JSON.parse(Buffer.concat(chunks)); requests.push(request);
      const messages = request.messages, task = JSON.stringify(messages.filter(m => m.role === "user"));
      const latestUser = JSON.stringify(messages.filter(m => m.role === "user").at(-1) ?? {});
      const tool = id => messages.filter(m => m.role === "tool" && m.tool_call_id === id);
      const call = (id, name, args) => ({ role: "assistant", tool_calls: [{ index: 0, id, type: "function", function: { name, arguments: JSON.stringify(args) } }] });
      let delta, finish = "stop";
      const implementation = reply ? await reply(request)
        : onboardingGuardianReply(request, childWrite) ?? onboardingImplementationReply(messages);
      if (implementation) {
        ({ delta, finish } = implementation);
      } else if (latestUser.includes("desktop-conversation-revised")) {
        delta = { role: "assistant", content: "編集後の依頼をこのプロジェクトで実行しました。" };
      } else if (latestUser.includes("desktop-conversation-stop")) {
        await Promise.race([stoppedRequestGate, new Promise(resolve => res.once("close", resolve))]);
        if (res.destroyed) return;
        delta = { role: "assistant", content: "停止されなかった依頼です。" };
      } else if (latestUser.includes("desktop-conversation-followup")) {
        delta = { role: "assistant", content: "追加の依頼にも、同じ共有チャットで回答しました。" };
      } else if (latestUser.includes("desktop-conversation-start")) {
        delta = { role: "assistant", content: "最初の依頼をこのプロジェクトで実行しました。" };
      } else if (task.includes("moyai-sample-numbers.csv")) {
        if (tool("sample-output").length) {
          delta = { role: "assistant", content: "件数は3、合計は60です。moyai-sample-result.md に結果を保存しました。" };
        } else if (tool("sample-read").length) {
          const contents = tool("sample-read")[0].content;
          if (!["10", "20", "30"].every(value => contents.includes(value))) throw new Error("Sample input did not traverse the shared asset path");
          delta = call("sample-output", "apply_patch", { patch_text: "*** Begin Patch\n*** Add File: moyai-sample-result.md\n+件数: 3\n+合計: 60\n*** End Patch" }); finish = "tool_calls";
        } else {
          const input = task.match(/\.moyai-shared-inputs-[^/]+\/moyai-sample-numbers\.csv/);
          if (!input) throw new Error("Sample has no materialized input snapshot");
          delta = call("sample-read", "read", { path: input[0] }); finish = "tool_calls";
        }
      } else if (task.includes("desktop-followup")) {
        if (tool("parent-child").length !== 1) throw new Error("Continuation lost or duplicated the original child result");
        delta = { role: "assistant", content: "追加依頼でも元の子の結果を一度だけ参照しました。" };
      } else if (task.includes("desktop-transfer-child")) {
        await childGate;
        const step = sharedApprovalStep(messages, "child-approval", "shell", childWrite);
        if (step) ({ delta, finish } = step);
        else if (tool("child-output").length) delta = { role: "assistant", content: "solver result: result.txt に解析結果を保存しました。" };
        else {
          delta = call("child-output", "apply_patch", { patch_text: "*** Begin Patch\n*** Add File: result.txt\n+shared solver result 日本語\n*** End Patch" }); finish = "tool_calls";
        }
      } else if (tool("parent-child").length) {
        if (tool("parent-child").length !== 1 || !tool("parent-child")[0].content.includes("solver result")) throw new Error("Parent did not consume the child exactly once");
        delta = { role: "assistant", content: "親は子の解析結果を一度だけ受け取りました。" };
      } else {
        if (!request.tools.some(t => t.function?.name === "shared_delegate")) throw new Error("Shared delegation tool is absent");
        delta = call("parent-child", "shared_delegate", { environment_id: "solver", title: "子の解析と成果保存", prompt: "desktop-transfer-child: create the controlled result file" }); finish = "tool_calls";
      }
      res.writeHead(200, { "Content-Type": "text/event-stream" });
      for (const [d, end] of [[delta, null], [{}, finish]]) res.write(`data: ${JSON.stringify({ id: "shared-workflow", object: "chat.completion.chunk", choices: [{ index: 0, delta: d, finish_reason: end }] })}\n\n`);
      res.end("data: [DONE]\n\n");
    } catch (error) { failures.push(error.message); res.writeHead(500, { "Content-Type": "application/json" }); res.end(JSON.stringify({ error: error.message })); }
  });
  server.on("connection", socket => { sockets.add(socket); socket.on("close", () => sockets.delete(socket)); });
  await new Promise((resolve, reject) => { server.once("error", reject); server.listen(0, "127.0.0.1", resolve); });
  return { baseUrl: `http://127.0.0.1:${server.address().port}/v1`, requests, failures, releaseChild: release,
    async close() { release(); releaseStoppedRequest(); const closed = new Promise(resolve => server.close(resolve)); for (const s of sockets) s.destroy(); await closed; } };
}
