import assert from "node:assert/strict";
import test from "node:test";
import { meterMatches, planReviewWireFailures, planReviewReply, reviewFeedbackMatches } from "../scenarios/run_plan_review.mjs";

function fixture() {
  const prompt = "read the guide and write a notice";
  const system = { role: "system", content: "ordinary instructions" };
  const work = [], messages = [system, { role: "user", content: prompt }];
  const report = planReviewReply(5).delta.content;
  for (let i = 0; i < 9; i++) {
    work.push({ messages: structuredClone(messages) });
    const { delta } = planReviewReply(i);
    messages.push(delta);
    if (delta.tool_calls) {
      const call = delta.tool_calls[0];
      messages.push({ role: "tool", tool_call_id: call.id, content: call.function.name === "read" ? "1: 受付は正午までです。" : "done" });
    }
    if (i === 5) messages.push({ role: "user", content: JSON.stringify({ "提出前の見直し（自動生成）": {
      "元の依頼": prompt, "読み取った資料（作業フォルダー基準）": { パス: ["guide.md"] },
      "変更したファイル（移動前・削除を含む）": { パス: ["notice.md"] },
    } }) });
  }
  const materials = [["./guide.md", "受付は正午までです。"], ["./notice.md", "受付は正午までです。\r\n"],
    ["依頼", prompt], ["回答案", report]].map(([source, text]) => ({ source, text, partial: false }));
  const verification = [materials, materials.slice(0, 3)].map(materials => ({
    messages: [system, { role: "user", content: JSON.stringify({ materials }) }],
  }));
  return { work, verification };
}

test("the same main work and one review must survive the two optional verification requests", () => {
  const { work, verification } = fixture();
  assert.deepEqual(planReviewWireFailures(work), []);
  assert.deepEqual(planReviewWireFailures(work, verification, true), []);
  assert.ok(planReviewWireFailures(work, verification).length);
  assert.ok(planReviewWireFailures(work, [], true).length);
  for (const mutate of [
    ({ work }) => work.push(work.at(-1)),
    ({ work }) => { work[6].messages[0].content += "review"; },
    ({ work }) => { work[6].messages.at(-1).content = "{}"; },
    ({ work }) => { work[6].messages.at(-1).content = work[6].messages.at(-1).content.replace("guide.md", "previous.md"); },
    ({ work }) => { work[8].messages.at(-1).tool_call_id = "source"; },
    ({ work }) => { work[7].messages.at(-1).content = "read failed"; },
    ({ work }) => { work[8].messages.at(-1).content = "締め切り変更"; },
    ({ verification }) => verification.reverse(),
    ({ verification }) => { verification[0].tools = [{ name: "write" }]; },
    ({ verification }) => { verification[1].messages[1].content = verification[1].messages[1].content.replace("正午", "夕方"); },
  ]) {
    const changed = fixture();
    mutate(changed);
    assert.ok(planReviewWireFailures(changed.work, changed.verification, true).length, String(mutate));
  }
});

test("a batch with no checks reports one visible warning only when verification is enabled", () => {
  const row = { row_kind: "system", title: "警告 · 実行環境", body: "形式検証の結果\n形式検証の実施を確認できません。" };
  const visible = { title: row.title, body: row.body };
  assert.equal(reviewFeedbackMatches(false, [], []), true);
  assert.equal(reviewFeedbackMatches(true, [row], [visible]), true);
  assert.equal(reviewFeedbackMatches(false, [row], [visible]), false);
  for (const [rows, rendered] of [[[], []], [[row], []], [[row, row], [visible, visible]],
    [[row], [visible, visible]], [[row], [{ ...visible, body: null }]], [[row], [{ ...visible, body: "確認済み" }]],
    [[{ ...row, body: "確認済み" }], [visible]], [[row], [{ ...visible, title: "完了" }]]]) {
    assert.equal(reviewFeedbackMatches(true, rows, rendered), false);
  }
});

test("token breakdown accounts for the visible parts, including zeros and unused capacity", () => {
  const meter = { used: 20, limit: 50, free: 30, parts: [["メッセージ", 20], ["メモリ", 0]] };
  const rows = [...meter.parts, ["空き容量", 30]];
  assert.ok(meterMatches(meter, rows));
  assert.equal(meterMatches(meter, [rows[0], rows[2]]), false);
  assert.equal(meterMatches({ ...meter, used: 19, free: 31 }, rows), false);
  assert.equal(meterMatches({ ...meter, limit: 20 }, rows), false);
  assert.equal(meterMatches(null, rows), false);
});
