// Full Desktop identities shared by manual-session tests. The composer observes its own copy.
export function manualCompletionTargets(sessionId, latestTurnId, workspacePath = "fixture", admissionRevision = "1") {
  return {
    workspace_path: workspacePath,
    draft_target: { workspacePath, sessionId, ownerGeneration: "1" },
    run_target: {
      workspacePath, sessionId, runtimeOwnerToken: "fixture-owner", permissionConfirmationId: null,
      expectedState: { kind: "idle", latestTurnId, admissionRevision },
    },
  };
}
