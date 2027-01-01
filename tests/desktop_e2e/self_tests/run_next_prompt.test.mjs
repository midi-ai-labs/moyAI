import assert from "node:assert/strict";
import test from "node:test";
import { matchesSuggestionRequest } from "../scenarios/run_next_prompt.mjs";

test("a suggestion only receives the expected conversation in order, without tool access", () => {
  const lines = [{ author: "user", text: "hello" }, { author: "assistant", text: "hi" }];
  const request = { messages: [
    { role: "system", content: "suggest" },
    { role: "user", content: JSON.stringify({ conversation: lines }) },
  ] };
  assert.equal(matchesSuggestionRequest(request, lines), true);
  assert.equal(matchesSuggestionRequest(request, lines.toReversed()), false);
  assert.equal(matchesSuggestionRequest(request, lines.slice(1)), false);
  assert.equal(matchesSuggestionRequest({ ...request, tools: [{ type: "function" }] }, lines), false);
  assert.equal(matchesSuggestionRequest({ ...request, messages: [...request.messages, { role: "tool" }] }, lines), false);
  assert.equal(matchesSuggestionRequest({ messages: [request.messages[0], { role: "user", content: "{" }] }, lines), false);
});
