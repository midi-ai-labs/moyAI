import {
  PostRenderFocusArbiter,
  type FocusArbiterResultKind,
  type FocusTargetElement,
  type PostRenderFocusIntent,
} from "../src/focus_arbiter.ts";

type FocusDocument = {
  readonly activeElement: Element | FocusTargetElement | null;
  readonly body?: FocusTargetElement;
  readonly documentElement?: FocusTargetElement;
};

/** Use the Desktop arbiter with a single deterministic animation frame. */
export function runFocusFrame(dom: FocusDocument, intent: PostRenderFocusIntent): FocusArbiterResultKind {
  const frames: Array<() => void> = [];
  const results: FocusArbiterResultKind[] = [];
  const arbiter = new PostRenderFocusArbiter({
    schedule: (frame) => frames.push(frame),
    cancel: () => { throw new Error("unexpected focus cancellation"); },
  }, {
    currentRenderCommit: () => 1, currentInteractionEpoch: () => 1n, interactionActive: () => false,
    activeElement: () => dom.activeElement as FocusTargetElement | null,
    bodyElement: () => dom.body ?? null, documentElement: () => dom.documentElement ?? null,
  });
  arbiter.schedule({ renderCommit: 1, interactionEpoch: 1n, intents: [intent], onResult: r => results.push(r.kind) });
  if (results.length || frames.length !== 1) throw new Error("expected one pending focus frame");
  frames[0]!();
  if (results.length !== 1) throw new Error("expected one focus result");
  return results[0]!;
}
