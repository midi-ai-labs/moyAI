import type { DesktopWebState } from "./types.ts";
import { composerSessionOwner } from "./view_state.ts";

/** One optional suggestion for the turn that just finished. A new submission retires it. */
export interface NextPrompt {
  readonly owner: string;
  readonly generation: string;
  requested: boolean;
  text: string | null;
}

type NextPromptState = Pick<DesktopWebState,
  "busy" | "run_status_key" | "draft_target" | "composer_commit_generation"
  | "composer_submit_mode" | "next_prompt_enabled">;

function belongs(next: NextPrompt, state: DesktopWebState): boolean {
  return next.owner === composerSessionOwner(state) && next.generation === state.composer_commit_generation;
}

/** Only a turn the user watched to its successful end earns a suggestion, never a reopened chat. */
export function turnJustCompleted(previous: NextPromptState | null, state: NextPromptState): boolean {
  if (!previous?.busy || state.busy || state.run_status_key !== "completed") return false;
  const session = state.draft_target.sessionId;
  return session !== null
    && (previous.draft_target.sessionId === null || previous.draft_target.sessionId === session);
}

export function advanceNextPrompt(
  current: NextPrompt | null,
  previous: DesktopWebState | null,
  state: DesktopWebState,
): NextPrompt | null {
  if (!turnJustCompleted(previous, state)) return current;
  return {
    owner: composerSessionOwner(state),
    generation: state.composer_commit_generation,
    requested: false,
    text: null,
  };
}

/** The conversation to ask about, once. Work the user already started typing is left alone. */
export function takeNextPromptRequest(next: NextPrompt | null, state: DesktopWebState): string | null {
  if (!next || next.requested || !belongs(next, state) || state.composer_submit_mode !== "new_request") return null;
  next.requested = true;
  return state.next_prompt_enabled && state.draft_prompt === "" ? state.draft_target.sessionId : null;
}

export function nextPromptText(next: NextPrompt | null, state: DesktopWebState): string | null {
  return next && state.next_prompt_enabled && state.composer_submit_mode === "new_request" && belongs(next, state)
    ? next.text : null;
}

/** Tab fills an empty box with the visible suggestion. Otherwise Tab keeps moving focus. */
export function acceptNextPrompt(
  event: Pick<KeyboardEvent, "key" | "shiftKey" | "ctrlKey" | "altKey" | "metaKey" | "target" | "preventDefault">,
): boolean {
  if (event.key !== "Tab" || event.shiftKey || event.ctrlKey || event.altKey || event.metaKey) return false;
  const prompt = event.target as HTMLTextAreaElement | null;
  if (prompt?.id !== "prompt" || prompt.value !== "" || !prompt.hasAttribute("data-next-prompt")) return false;
  event.preventDefault();
  prompt.value = prompt.placeholder;
  prompt.setSelectionRange(prompt.value.length, prompt.value.length);
  prompt.dispatchEvent(new Event("input", { bubbles: true }));
  return true;
}
