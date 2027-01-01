import type { ActionContext } from "../src/actions.ts";
import type { DesktopViewState } from "../src/types.ts";
import { createUiLocalState, sessionSettingsMutationAvailability } from "../src/ui_state.ts";
import { sessionSettingsMutationPending } from "../src/session_settings_state.ts";
import { deviceNetworkPresentation } from "../src/device_network_state.ts";
import { sharedWorkPresentation } from "../src/shared_work_state.ts";
import { mcpHistoryPresentation } from "../src/mcp_history_state.ts";
import { hubPresentation } from "../src/hub_state.ts";
import {
  createDesktopRenderModel,
  DEFAULT_DESKTOP_RENDER_LOCAL_PRESENTATION,
} from "../src/render_projection.ts";

export interface MutationCall {
  name: string;
  args?: Record<string, unknown>;
}

// Actions read the latest projection and local drafts again at dispatch time.
export function actionContext(
  current: DesktopViewState,
  calls: MutationCall[] = [],
  rerender: () => void = () => {},
  uiState = createUiLocalState(),
): ActionContext {
  return {
    uiState,
    getProjection: () => current,
    getViewState: () => current,
    getRenderModel: () => createDesktopRenderModel(current, {
      ...DEFAULT_DESKTOP_RENDER_LOCAL_PRESENTATION,
      hub: hubPresentation(uiState.hub),
      mcpHistory: mcpHistoryPresentation(uiState.mcpHistory),
      deviceNetwork: deviceNetworkPresentation(uiState.deviceNetwork),
      sharedWork: sharedWorkPresentation(uiState.sharedWork),
      localMessageEdit: { pending: uiState.localMessageEdit.pending, error: uiState.localMessageEdit.error },
      sessionSettings: {
        draft: uiState.sessionSettings.draft,
        dirty: uiState.sessionSettings.dirty,
        validation: uiState.sessionSettings.validation,
        mutationPending: sessionSettingsMutationPending(uiState.sessionSettings),
        availability: sessionSettingsMutationAvailability(uiState.sessionSettings, current.session_settings),
      },
      artifactPane: {
        ...DEFAULT_DESKTOP_RENDER_LOCAL_PRESENTATION.artifactPane,
        collapsed: uiState.artifactPaneCollapsed,
        paneTabs: { ...uiState.paneTabs },
        mode: uiState.artifactPaneMode,
        selectedAgentPath: uiState.selectedAgentPath,
        selectedAgentExecution: null,
      },
      attachmentTrayOpen: uiState.attachmentTrayOpen,
      configMutationPending: uiState.activeConfigMutationGeneration !== null
        || uiState.externalConfigMutationPending
        || (
          current.overlay === "config"
          && uiState.localConfirmationDecisionPending
          && uiState.pendingLocalConfirmation === null
        ),
      doclingReadinessRequestPending: uiState.doclingReadinessTransaction.active !== null,
      initialSetup: {
        ...DEFAULT_DESKTOP_RENDER_LOCAL_PRESENTATION.initialSetup,
        step: uiState.initialSetup.step,
        guided: uiState.initialSetup.guided,
        finishPending: uiState.initialSetup.activeFinish !== null,
        auxiliaryPendingKind: uiState.initialSetupAuxiliary.active?.kind ?? null,
      },
      modal: {
        localConfirmation: uiState.pendingLocalConfirmation,
        localDecisionPending: uiState.localConfirmationDecisionPending,
        localDecisionError: uiState.localConfirmationDecisionError,
        permissionInput: uiState.permissionInput?.id === current.confirmation_id ? uiState.permissionInput : undefined,
        permissionDecision: uiState.permissionDecision,
      },
      recoverableError: uiState.recoverableError,
      windowMaximized: uiState.windowMaximized,
    }),
    mutate: async (name: string, args?: Record<string, unknown>) => {
      calls.push({ name, args });
    },
    insertCommandFromPalette: async (state: DesktopViewState, index: number) => {
      const row = state.command_rows[index];
      if (!row) return;
      calls.push({
        name: "insert_command",
        args: {
          index,
          expectedTarget: {
            workspacePath: state.workspace_path,
            ownerProjectId: state.project_rows[state.selected_project_index]?.project_id ?? null,
            ownerSessionId: state.session_rows[state.selected_session_index]?.session_id ?? null,
            rowId: row.path,
          },
          expectedDraftTarget: state.draft_target,
        },
      });
    },
    invalidateCommandPaletteInsertion: () => {},
    rerender,
    prepareConfigSnapshot: () => [],
    prepareConfigMutation: () => [],
    recoverCommandConflict: () => false,
    reportError: () => {},
    acceptProjection: () => {},
    waitForInteractionIdle: async () => {},
    submitPermissionDecision: async () => {},
    submitRunStop: async (state: DesktopViewState) => {
      calls.push({
        name: "cancel_run",
        args: { expectedTarget: state.stop_target },
      });
    },
    setWindowMaximized: () => {},
    loadAgentExecution: async () => {},
    loadPreviousAgentExecutionPage: async () => {},
    openFileView: async () => {},
    loadSideChatModels: async args => ({ ...args, configGeneration: args.expectedConfigGeneration, models: [] }),
    jumpToHistoryAnchor: () => {},
    desktopWindow: {
      hide: async () => {},
      minimize: async () => {},
      toggleMaximize: async () => {},
      startDragging: async () => {},
    },
  };
}
