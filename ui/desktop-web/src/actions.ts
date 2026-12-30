import { command } from "./api.ts";
import { cancelSharedConfirmation, cancelSharedRename, cancelSharedRevision, confirmSharedConfirmation, openHubProject, openSharedWork, refreshSharedWork, requestSharedConfirmation, saveSharedRename, saveSharedRevision, sharedWorkAction, startSharedRename, startSharedRevision } from "./shared_work_actions.ts";
import { sharedWorkActionEnabled } from "./shared_work_state.ts";
import { localRevisionActionEnabled, prepareLocalMessageEdit } from "./local_revision_source.ts";
import { bindProjectFolder, cancelExecutionProjectLeave, confirmExecutionProjectLeave, deviceExecutionAction, deviceExecutionActionEnabled, executionProjectLeaveEnabled, projectFolderBindingEnabled, requestExecutionProjectLeave } from "./device_execution.ts";
import { receiverBlocksLocalSend, receiverServiceStopEnabled, receiverStopEnabled, stopReceiverAttempt, stopReceiverService } from "./receiver_activity.ts";
import { originAllStopEnabled, originAppsStopEnabled, stopOriginAll, stopOriginApps } from "./origin_work.ts";
import { openHub, refreshHub, saveHubReview, selectHubTab } from "./hub_actions.ts";
import { deleteSavedDevicePeer, importDeviceNetwork, joinDeviceNetwork, leaveDeviceNetwork, loadDeviceNetwork, refreshDeviceNetwork, resetDeviceNetwork } from "./device_network_actions.ts";
import { deviceCanJoin } from "./device_network_state.ts";
import { deviceCanDiagnose, diagnoseDeviceNetwork } from "./device_network_diagnostics.ts";
import { hubCanSave } from "./hub_state.ts";
import { openMcpHistory, reloadMcpHistory, selectMcpHistoryDirection, selectMcpHistory, pageMcpHistory, operateMcpHistory } from "./mcp_history_actions.ts";
import { selectedMcpHistoryRow } from "./mcp_history_state.ts";
import { snapshotAgentInterruptTarget } from "./agent_interrupt_contract.ts";
import { snapshotPromptReviewMutationTarget } from "./composer_target_contract.ts";
import {
  beginConfigMutation,
  configCommandValues,
  configMutationPending,
  finishConfigMutation,
  replaceCompleteConfigDraft,
  type ConfigValueInput,
} from "./config_mutation.ts";
import {
  beginLocalDecision,
  failLocalDecision,
  finishLocalDecision,
  type PermissionReviewDecision,
} from "./decision_state.ts";
import { turnPageLoadPending } from "./history_navigation.ts";
import {
  navigationIsIdle,
  sessionActionIndex,
  sessionRowActionAvailable,
} from "./navigation_state.ts";
import { rowMutationArgs } from "./row_target.ts";
import { openMemory } from "./project_memory.ts";
import { settingsCloseTargetStillMatches, type SettingsActionFocusContinuation } from "./settings_surface.ts";
import {
  advanceInitialSetupStep,
  beginInitialSetupFinish,
  finishInitialSetup,
  retreatInitialSetupStep,
  validateInitialSetupStep,
} from "./initial_setup_state.ts";
import {
  beginInitialSetupAuxiliaryRequest,
  finishInitialSetupAuxiliaryRequest,
  initialSetupAuxiliaryPendingKind,
  initialSetupImportedConfigReference,
  recordInitialSetupDoclingReadinessOwner,
  recordInitialSetupImportedSource,
} from "./initial_setup_auxiliary_state.ts";
import {
  beginSessionSettingsMutation,
  clearSessionSettings,
  finishSessionSettingsMutation,
  reconcileSessionSettings,
  sameSessionSettingsRootOwner,
  sameSessionSettingsTarget,
} from "./session_settings_state.ts";
import {
  beginQuickChatDeleteFocusContinuation,
} from "./quick_chat_delete_focus_continuation.ts";
import type { DesktopRenderModel } from "./render_projection.ts";
import { runCanBeCancelled } from "./run_control.ts";
import type {
  ConfigMutationTarget,
  DesktopViewState,
  DesktopWebState,
  ProjectRow,
  ProviderProfile,
  RowMutationTarget,
  SessionSettingsMutationTarget,
  SessionRow,
  SideChatCatalogResult,
  SideChatPendingQuote,
} from "./types.ts";
import {
  appendQuoteToSideChatDraft,
  beginDoclingReadinessRequest,
  beginSideChatCatalogLoad,
  failSideChatCatalogLoad,
  finishDoclingReadinessRequest,
  finishSideChatCatalogLoad,
  openAgentPane,
  openSideChatPane,
  sessionSettingsDraftFromProjection,
  sessionSettingsMutationAvailability,
  setArtifactPaneCollapsed,
  showAgentList,
  showOutputPane,
  closePaneTab,
  sideChatDeleteConfirmationStillTargets,
  sideChatDraftIsDirty,
  sideChatDraftForState,
  sideChatMutationPending,
  sideChatOperationsOpen,
  sideChatOwnerSessionId,
  sideChatPendingQuoteFromProjection,
  sameSideChatPendingQuote,
  type UiLocalState,
} from "./ui_state.ts";
import {
  closeFileViewTab,
  normalizeFileViewPath,
  selectFileViewTab,
  setFileViewMode,
  type FileViewMode,
} from "./file_view_state.ts";

/** A file tab needs a path; Rust checks that the path is inside the workspace. */
function fileViewAvailable(state: DesktopViewState, path: string): boolean {
  return normalizeFileViewPath(path).length > 0 && state.workspace_path.trim().length > 0;
}
import {
  composerCapabilities,
  beginProviderCatalogRequest,
  draftMutationTarget,
  providerCapabilities,
  providerDraftPayload,
  synchronizeInitialSetupProviderDraft,
} from "./view_state.ts";
import {
  doclingReadinessEndpoint,
  validateConfigFieldValues,
} from "./utils.ts";

export type ActionMenu = "file" | "edit" | "view" | "help";

export interface ActionPayload {
  index: number;
  value: string;
  activationSource?: "shortcut";
  sideChatQuote?: SideChatPendingQuote | null;
  sideChatQuoteOwnerSessionId?: string | null;
}

export interface ActionContext {
  desktopWindow: {
    hide: () => Promise<void>;
    minimize: () => Promise<void>;
    toggleMaximize: () => Promise<void>;
    startDragging: () => Promise<void>;
  };
  uiState: UiLocalState;
  getProjection: () => DesktopWebState | null;
  getViewState: () => DesktopViewState | null;
  getRenderModel: () => DesktopRenderModel | null;
  acceptProjection: (state: DesktopWebState, render?: boolean, settingsAction?: SettingsActionFocusContinuation) => void;
  waitForInteractionIdle: () => Promise<void>;
  rerender: (forceRender?: boolean) => void;
  mutate: (
    name: string,
    args?: Record<string, unknown>,
    activationSource?: ActionPayload["activationSource"],
  ) => Promise<void>;
  insertCommandFromPalette: (state: DesktopViewState, index: number) => Promise<void>;
  invalidateCommandPaletteInsertion: () => void;
  recoverCommandConflict: (error: unknown) => boolean;
  reportError: (error: unknown) => void;
  prepareConfigMutation: (target: ConfigMutationTarget) => ConfigValueInput[] | null;
  prepareConfigSnapshot: (target: ConfigMutationTarget) => ConfigValueInput[] | null;
  submitPermissionDecision: (decision: PermissionReviewDecision, withComment?: boolean) => Promise<void>;
  submitRunStop: (state: DesktopViewState) => Promise<void>;
  setWindowMaximized: (maximized: boolean) => void;
  loadAgentExecution: (state: DesktopWebState, agentPath: string) => Promise<void>;
  loadPreviousAgentExecutionPage: (state: DesktopWebState, agentPath: string) => Promise<void>;
  /** Opens or reloads a file tab; `mode` null keeps the tab's current mode. */
  openFileView: (state: DesktopWebState, path: string, mode: FileViewMode | null) => Promise<void>;
  loadSideChatModels: (args: {
    baseUrl: string;
    providerProfile: ProviderProfile;
    apiKeyEnv: string;
    expectedConfigGeneration: string;
  }) => Promise<SideChatCatalogResult>;
  jumpToHistoryAnchor: (anchorId: string) => void;
}

export interface ActionDefinition {
  id: string;
  label: string;
  shortcut?: string;
  menu?: ActionMenu;
  palette?: boolean;
  enabled: (model: DesktopRenderModel, payload: ActionPayload) => boolean;
  run: (state: DesktopViewState, context: ActionContext, payload: ActionPayload) => void | Promise<void>;
}

interface ActionSourceDefinition extends Omit<ActionDefinition, "enabled"> {
  enabled?: (
    state: DesktopViewState,
    payload: ActionPayload,
    model: DesktopRenderModel,
  ) => boolean;
}

function always(): boolean {
  return true;
}

function doclingReadinessCheckEnabled(
  state: DesktopViewState,
  model: DesktopRenderModel,
): boolean {
  const enabled = state.config_fields.find((field) => field.key === "docling.enabled")
    ?.value.trim().toLowerCase() === "true";
  if (state.overlay === "initial_setup") {
    return startupSetupRequired(state)
      && state.startup.setup_target !== null
      && (model.local.initialSetup.step === "tools" || (model.local.initialSetup.guided === true && model.local.initialSetup.step === "finish"))
      && enabled
      && validateInitialSetupStep(
        "finish",
        state.config_fields,
        currentConfigValues(state),
      ).ok
      && state.docling_readiness.status !== "checking"
      && !model.local.configMutationPending
      && model.local.initialSetup.auxiliaryPendingKind === null;
  }
  return state.overlay === "config"
    && enabled
    && !state.config_draft.dirty
    && state.config_draft.external_owner_mutation_open
    && state.docling_readiness.status !== "checking"
    && !model.local.configMutationPending
    && !model.local.doclingReadinessRequestPending;
}

async function runWithoutRender(name: string, context: ActionContext): Promise<void> {
  context.acceptProjection(await command<DesktopWebState>(name), false);
}

function selectedSessionAvailable(state: DesktopWebState): boolean {
  return state.selected_session_index >= 0 && state.session_rows[state.selected_session_index] !== undefined;
}

function selectedArtifactAvailable(state: DesktopWebState): boolean {
  return state.selected_artifact_index >= 0
    && state.artifact_rows[state.selected_artifact_index] !== undefined;
}

function targetSessionIndex(state: DesktopWebState, payload: ActionPayload): number {
  return sessionActionIndex(state.selected_session_index, payload.index);
}

function targetSessionAvailable(state: DesktopWebState, payload: ActionPayload): boolean {
  // A sidebar row is explicit; palette fallback must not select a hidden local session.
  if (state.hub_project_open === true && payload.index < 0) return false;
  const index = targetSessionIndex(state, payload);
  return sessionRowActionAvailable(
    state.session_rows.length,
    state.selected_session_index,
    payload.index,
  ) && state.session_rows[index] !== undefined;
}

function targetSessionNotBusy(state: DesktopWebState, payload: ActionPayload): boolean {
  return targetSessionAvailable(state, payload) && navigationIsIdle(state);
}

function targetSessionRow(state: DesktopWebState, payload: ActionPayload): SessionRow | undefined {
  return state.session_rows[targetSessionIndex(state, payload)];
}

function targetSessionActive(state: DesktopWebState, payload: ActionPayload): boolean {
  return targetSessionNotBusy(state, payload) && targetSessionRow(state, payload)?.loaded_status === "active";
}

function targetSessionInterruptable(state: DesktopWebState, payload: ActionPayload): boolean {
  return targetSessionActive(state, payload)
    && Boolean(targetSessionRow(state, payload)?.interrupt_target);
}

function targetSessionInactive(state: DesktopWebState, payload: ActionPayload): boolean {
  return targetSessionNotBusy(state, payload) && targetSessionRow(state, payload)?.loaded_status !== "active";
}

function targetSessionArchiveable(state: DesktopWebState, payload: ActionPayload): boolean {
  const row = targetSessionRow(state, payload);
  return targetSessionInactive(state, payload) && row?.archived === false;
}

function targetSessionRestorable(state: DesktopWebState, payload: ActionPayload): boolean {
  const row = targetSessionRow(state, payload);
  return targetSessionNotBusy(state, payload) && row?.archived === true;
}

function targetQuickChatDeleteAvailable(state: DesktopWebState, payload: ActionPayload): boolean {
  const row = state.chat_session_rows[payload.index];
  return Boolean(row) && row.loaded_status !== "active" && navigationIsIdle(state);
}

async function runConfigMutation(
  name: "apply_session_config" | "save_global_config",
  context: ActionContext,
): Promise<void> {
  if (configMutationPending(context.uiState)) return;
  const current = context.getViewState();
  if (!current) return;
  if (!current.config_draft.commit_enabled) return;
  const values = context.prepareConfigMutation(current.config_target);
  if (!values) return;
  const request = beginConfigMutation(context.uiState, current.config_target);
  context.rerender();
  let state: DesktopWebState;
  let succeeded: boolean;
  try {
    [state, succeeded] = await command<[DesktopWebState, boolean]>(name, {
      values,
      expectedTarget: request.target,
    });
  } catch (error) {
    const finished = finishConfigMutation(
      context.uiState,
      request,
      false,
      request.target,
      context.getViewState()?.config_target ?? null,
    );
    if (context.recoverCommandConflict(error)) return;
    if (!finished) return;
    context.rerender();
    context.reportError(error);
    return;
  }
  if (!finishConfigMutation(
    context.uiState,
    request,
    succeeded,
    state.config_target,
    context.getViewState()?.config_target ?? null,
  )) return;
  context.acceptProjection(state);
}

function currentConfigValues(state: DesktopViewState): ConfigValueInput[] {
  return state.config_fields.map((field) => ({ key: field.key, text: field.value }));
}

interface InitialSetupConfigImportResult {
  sourcePath: string;
  importGeneration: string;
  values: Array<ConfigValueInput & { sensitive: boolean; configured: boolean }>;
}

async function loadInitialSetupConfigToml(
  state: DesktopViewState,
  context: ActionContext,
): Promise<void> {
  const setupTarget = state.startup.setup_target;
  if (
    !startupSetupRequired(state)
    || state.overlay !== "initial_setup"
    || context.uiState.initialSetup.step !== "start"
    || setupTarget === null
    || configMutationPending(context.uiState)
  ) return;
  const request = beginInitialSetupAuxiliaryRequest(
    context.uiState.initialSetupAuxiliary,
    "import",
    setupTarget,
    state.config_target,
    context.uiState.configDraftRevision,
  );
  if (!request) return;
  context.rerender();
  try {
    const result = await command<InitialSetupConfigImportResult | null>(
      "load_initial_setup_config_toml",
      {
        expectedConfigTarget: request.configTarget,
        expectedSetupTarget: request.setupTarget,
      },
    );
    const current = context.getViewState();
    const accepted = finishInitialSetupAuxiliaryRequest(
      context.uiState.initialSetupAuxiliary,
      request,
      current?.startup.setup_target ?? null,
      current?.config_target ?? request.configTarget,
      context.uiState.configDraftRevision,
    );
    if (!accepted || current === null) {
      context.rerender();
      return;
    }
    if (result === null) {
      context.rerender();
      return;
    }
    if (!completeImportedConfigIsValid(current, result.values)) {
      context.rerender();
      context.reportError("選択したTOMLの設定項目が現在のschemaと一致しませんでした。");
      return;
    }
    if (!replaceCompleteConfigDraft(
      context.uiState,
      current.config_target,
      current.config_fields.map((field) => ({
        key: field.key,
        text: context.uiState.configDraftBaselineValues.get(field.key) ?? field.value,
      })),
      result.values,
    )) {
      context.rerender();
      context.reportError("選択したTOMLファイルの設定を読み込めませんでした。");
      return;
    }
    const importedView = context.getViewState();
    if (importedView) {
      synchronizeInitialSetupProviderDraft(importedView, context.uiState);
    }
    recordInitialSetupImportedSource(
      context.uiState.initialSetupAuxiliary,
      current.startup.setup_target!,
      current.config_target,
      result.sourcePath,
      result.importGeneration,
      result.values
        .filter((value) => value.sensitive && value.configured)
        .map((value) => value.key),
    );
    context.rerender();
  } catch (error) {
    const current = context.getViewState();
    finishInitialSetupAuxiliaryRequest(
      context.uiState.initialSetupAuxiliary,
      request,
      current?.startup.setup_target ?? null,
      current?.config_target ?? request.configTarget,
      context.uiState.configDraftRevision,
    );
    if (context.recoverCommandConflict(error)) return;
    context.rerender();
    context.reportError(error);
  }
}

async function chooseInitialSetupPurpose(
  state: DesktopViewState,
  context: ActionContext,
  purpose: "personal" | "execution" | "team" | "hosting",
): Promise<void> {
  const target = state.startup.setup_target;
  if (!target || !initialSetupNavigationEnabled(state, context) || context.uiState.initialSetup.step !== "start") return;
  const request = beginInitialSetupAuxiliaryRequest(context.uiState.initialSetupAuxiliary, "purpose",
    target, state.config_target, context.uiState.configDraftRevision);
  if (!request) return;
  context.rerender();
  try {
    const next = await command<DesktopWebState>("choose_initial_setup_purpose", {
      purpose, expectedSetupTarget: request.setupTarget, expectedConfigTarget: request.configTarget,
    });
    const current = context.getViewState();
    const accepted = finishInitialSetupAuxiliaryRequest(context.uiState.initialSetupAuxiliary, request,
      current?.startup.setup_target ?? null, current?.config_target ?? request.configTarget, context.uiState.configDraftRevision);
    if (!accepted) return context.rerender();
    context.acceptProjection(next);
    if (purpose === "personal") {
      context.uiState.initialSetup.guided = true;
      context.uiState.initialSetup.step = "provider";
      context.rerender();
    } else if (purpose === "execution") {
      await loadDeviceNetwork(context);
    } else if (purpose === "team") {
      await refreshSharedWork(context);
    }
  } catch (error) {
    const current = context.getViewState();
    finishInitialSetupAuxiliaryRequest(context.uiState.initialSetupAuxiliary, request,
      current?.startup.setup_target ?? null, current?.config_target ?? request.configTarget, context.uiState.configDraftRevision);
    if (context.recoverCommandConflict(error)) return;
    context.rerender();
    context.reportError(error);
  }
}

async function startInitialSetupWithHub(state: DesktopViewState, context: ActionContext): Promise<void> {
  const setupTarget = state.startup.setup_target;
  if (!initialSetupNavigationEnabled(state, context) || !setupTarget || context.uiState.initialSetup.step !== "start") return;
  const request = beginInitialSetupAuxiliaryRequest(context.uiState.initialSetupAuxiliary, "import",
    setupTarget, state.config_target, context.uiState.configDraftRevision);
  if (!request) return;
  context.rerender();
  try {
    const next = await command<DesktopWebState>("device_network_initial_setup_import", {
      expectedSetupTarget: request.setupTarget, expectedConfigTarget: request.configTarget,
    });
    const current = context.getViewState();
    const accepted = finishInitialSetupAuxiliaryRequest(context.uiState.initialSetupAuxiliary, request,
      current?.startup.setup_target ?? null, current?.config_target ?? request.configTarget, context.uiState.configDraftRevision);
    if (accepted) {
      context.uiState.hub.tab = "devices";
      context.acceptProjection(next);
    } else context.rerender();
  } catch (error) {
    const current = context.getViewState();
    finishInitialSetupAuxiliaryRequest(context.uiState.initialSetupAuxiliary, request,
      current?.startup.setup_target ?? null, current?.config_target ?? request.configTarget, context.uiState.configDraftRevision);
    if (context.recoverCommandConflict(error)) return;
    context.rerender();
    context.reportError(error);
  }
}

function completeImportedConfigIsValid(
  state: DesktopViewState,
  values: readonly ConfigValueInput[],
): boolean {
  const expectedKeys = new Set(state.config_fields.map((field) => field.key));
  const actualKeys = new Set(values.map((value) => value.key));
  return values.length === state.config_fields.length
    && actualKeys.size === values.length
    && actualKeys.size === expectedKeys.size
    && Array.from(expectedKeys).every((key) => actualKeys.has(key))
    && validateConfigFieldValues(state.config_fields, values).ok;
}

async function checkInitialSetupDoclingReadiness(
  state: DesktopViewState,
  context: ActionContext,
): Promise<void> {
  const setupTarget = state.startup.setup_target;
  const values = currentConfigValues(state);
  const baseUrl = values.find((value) => value.key === "docling.base_url")?.text ?? "";
  const readinessEndpoint = doclingReadinessEndpoint(baseUrl);
  if (
    !startupSetupRequired(state)
    || state.overlay !== "initial_setup"
    || !(context.uiState.initialSetup.step === "tools" || (context.uiState.initialSetup.guided && context.uiState.initialSetup.step === "finish"))
    || setupTarget === null
    || readinessEndpoint === null
    || !validateInitialSetupStep("finish", state.config_fields, values).ok
  ) return;
  const request = beginInitialSetupAuxiliaryRequest(
    context.uiState.initialSetupAuxiliary,
    "docling_readiness",
    setupTarget,
    state.config_target,
    context.uiState.configDraftRevision,
    readinessEndpoint,
  );
  if (!request) return;
  context.rerender();
  try {
    const imported = initialSetupImportedConfigReference(
      context.uiState.initialSetupAuxiliary,
      setupTarget,
      state.config_target,
    );
    const nextState = await command<DesktopWebState>(
      "check_initial_setup_docling_readiness",
      {
        values,
        expectedConfigTarget: request.configTarget,
        expectedSetupTarget: request.setupTarget,
        importGeneration: imported?.importGeneration ?? null,
      },
    );
    const current = context.getViewState();
    const accepted = finishInitialSetupAuxiliaryRequest(
      context.uiState.initialSetupAuxiliary,
      request,
      current?.startup.setup_target ?? null,
      current?.config_target ?? request.configTarget,
      context.uiState.configDraftRevision,
    );
    if (accepted) {
      recordInitialSetupDoclingReadinessOwner(
        context.uiState.initialSetupAuxiliary,
        request,
      );
    }
    context.acceptProjection(nextState);
    context.rerender();
  } catch (error) {
    const current = context.getViewState();
    finishInitialSetupAuxiliaryRequest(
      context.uiState.initialSetupAuxiliary,
      request,
      current?.startup.setup_target ?? null,
      current?.config_target ?? request.configTarget,
      context.uiState.configDraftRevision,
    );
    if (context.recoverCommandConflict(error)) return;
    context.rerender();
    context.reportError(error);
  }
}

function initialSetupNavigationEnabled(
  state: DesktopViewState,
  context: ActionContext,
): boolean {
  return startupSetupRequired(state)
    && state.overlay === "initial_setup"
    && state.startup.setup_target !== null
    && !configMutationPending(context.uiState)
    && initialSetupAuxiliaryPendingKind(context.uiState.initialSetupAuxiliary) === null
    && context.uiState.initialSetup.activeFinish === null;
}

function moveInitialSetupForward(state: DesktopViewState, context: ActionContext): void {
  if (!initialSetupNavigationEnabled(state, context)) return;
  if (context.uiState.initialSetup.step === "start") context.uiState.initialSetup.guided = false;
  advanceInitialSetupStep(
    context.uiState.initialSetup,
    state.config_fields,
    currentConfigValues(state),
  );
  context.rerender();
}

function moveInitialSetupBack(state: DesktopViewState, context: ActionContext): void {
  if (!initialSetupNavigationEnabled(state, context)) return;
  if (retreatInitialSetupStep(context.uiState.initialSetup)) context.rerender();
}

async function finishInitialSetupFlow(
  state: DesktopViewState,
  context: ActionContext,
): Promise<void> {
  const setupTarget = state.startup.setup_target;
  if (
    !initialSetupNavigationEnabled(state, context)
    || setupTarget === null
  ) return;
  const values = context.prepareConfigSnapshot(state.config_target);
  if (!values) return;
  const finishRequest = beginInitialSetupFinish(
    context.uiState.initialSetup,
    setupTarget,
    state.config_target,
    context.uiState.configDraftRevision,
    state.config_fields,
    values,
  );
  if (!finishRequest) return;
  const configRequest = beginConfigMutation(context.uiState, state.config_target);
  context.rerender();

  try {
    const imported = initialSetupImportedConfigReference(
      context.uiState.initialSetupAuxiliary,
      setupTarget,
      state.config_target,
    );
    const [nextState, succeeded] = await command<[DesktopWebState, boolean]>(
      "finish_initial_setup",
      {
        values: configCommandValues(context.uiState, state.config_target, values),
        expectedConfigTarget: finishRequest.configTarget,
        expectedSetupTarget: finishRequest.setupTarget,
        importGeneration: imported?.importGeneration ?? null,
      },
    );
    const currentTarget = context.getViewState()?.config_target ?? finishRequest.configTarget;
    const setupAccepted = finishInitialSetup(
      context.uiState.initialSetup,
      finishRequest,
      currentTarget,
      context.uiState.configDraftRevision,
      {
        succeeded,
        setupTarget: nextState.startup.setup_target,
        configTarget: nextState.config_target,
      },
    );
    const configAccepted = finishConfigMutation(
      context.uiState,
      configRequest,
      succeeded,
      nextState.config_target,
      currentTarget,
    );
    if (setupAccepted && configAccepted && state.startup.onboarding_intent === "execution" && nextState.overlay === "hub") {
      context.uiState.hub.tab = "devices";
    }
    context.acceptProjection(nextState);
    if (setupAccepted && configAccepted && state.startup.onboarding_intent === "execution" && nextState.overlay === "hub") {
      await selectHubTab(context, "devices");
    }
    if (!setupAccepted || !configAccepted) {
      context.reportError("初期設定の保存中に設定対象が変更されました。現在の内容を確認してください。");
    }
  } catch (error) {
    const currentTarget = context.getViewState()?.config_target ?? finishRequest.configTarget;
    finishInitialSetup(
      context.uiState.initialSetup,
      finishRequest,
      currentTarget,
      context.uiState.configDraftRevision,
      {
        succeeded: false,
        setupTarget: finishRequest.setupTarget,
        configTarget: finishRequest.configTarget,
      },
    );
    finishConfigMutation(
      context.uiState,
      configRequest,
      false,
      finishRequest.configTarget,
      currentTarget,
    );
    if (context.recoverCommandConflict(error)) return;
    context.rerender();
    context.reportError(error);
  }
}

function currentSessionSettingsTarget(
  state: DesktopViewState,
): SessionSettingsMutationTarget | null {
  return state.overlay === "session_settings"
    && state.session_settings.available
    ? state.session_settings.target
    : null;
}

async function applySessionSettings(
  state: DesktopViewState,
  context: ActionContext,
): Promise<void> {
  const target = currentSessionSettingsTarget(state);
  const availability = sessionSettingsMutationAvailability(
    context.uiState.sessionSettings,
    state.session_settings,
  );
  if (
    target === null
    || !availability.enabled
    || context.uiState.externalConfigMutationPending
    || configMutationPending(context.uiState)
  ) return;
  const request = beginSessionSettingsMutation(context.uiState.sessionSettings, target);
  if (!request) return;
  context.uiState.externalConfigMutationPending = true;
  context.rerender();
  try {
    const [nextState, succeeded] = await command<[DesktopWebState, boolean]>(
      "apply_session_settings",
      {
        input: {
          baseUrl: request.draft.baseUrl,
          model: request.draft.model,
          providerProfile: request.draft.providerProfile,
          apiKeyEnv: request.draft.apiKeyEnv,
          accessMode: request.draft.accessMode,
          contextWindow: request.draft.contextWindow,
        },
        expectedTarget: request.target,
      },
    );
    const settlementTarget = nextState.session_settings.target;
    const accepted = settlementTarget !== null
      && finishSessionSettingsMutation(context.uiState.sessionSettings, request, {
        succeeded,
        target: settlementTarget,
        values: sessionSettingsDraftFromProjection(nextState.session_settings),
      });
    if (!accepted) {
      finishSessionSettingsMutation(context.uiState.sessionSettings, request, {
        succeeded: false,
        target: request.target,
        values: request.draft,
      });
    }
    context.acceptProjection(nextState);
    if (!accepted) {
      context.reportError("設定対象のチャットが変わりました。変更したいチャットの設定を開き直してください。");
    }
  } catch (error) {
    finishSessionSettingsMutation(context.uiState.sessionSettings, request, {
      succeeded: false,
      target: request.target,
      values: request.draft,
    });
    if (context.recoverCommandConflict(error)) return;
    context.rerender();
    context.reportError(error);
  } finally {
    context.uiState.externalConfigMutationPending = false;
    context.rerender();
  }
}

async function requestSessionSettingsClose(
  state: DesktopViewState,
  context: ActionContext,
): Promise<void> {
  const target = currentSessionSettingsTarget(state);
  const owner = context.uiState.sessionSettings.owner;
  if (context.uiState.sessionSettings.activeMutation !== null) return;
  if (!context.uiState.sessionSettings.dirty) {
    await context.mutate("close_overlay");
    return;
  }
  const confirmationTarget = owner ?? target;
  if (
    confirmationTarget === null
    || owner === null
    || !sameSessionSettingsRootOwner(owner, confirmationTarget)
  ) return;
  finishLocalDecision(context.uiState);
  context.uiState.pendingLocalConfirmation = {
    kind: "session_settings_close",
    expectedTarget: { ...confirmationTarget },
  };
  context.rerender();
}

async function confirmSessionSettingsDiscardClose(context: ActionContext): Promise<void> {
  const pending = context.uiState.pendingLocalConfirmation;
  const current = context.getViewState();
  const target = current?.session_settings.target ?? null;
  const owner = context.uiState.sessionSettings.owner;
  if (
    pending?.kind !== "session_settings_close"
    || context.uiState.localConfirmationDecisionPending
    || owner === null
    || !context.uiState.sessionSettings.dirty
    || !sameSessionSettingsTarget(pending.expectedTarget, owner)
    || (target !== null && !sameSessionSettingsRootOwner(pending.expectedTarget, target))
  ) return;
  if (!beginLocalDecision(context.uiState, true)) return;
  context.rerender();
  try {
    const nextState = await command<DesktopWebState>("close_overlay");
    if (nextState.overlay === "session_settings") {
      failLocalDecision(context.uiState, "チャットの設定を閉じられませんでした。もう一度お試しください。");
      context.acceptProjection(nextState);
      return;
    }
    clearSessionSettings(context.uiState.sessionSettings);
    finishLocalDecision(context.uiState);
    context.uiState.pendingLocalConfirmation = null;
    context.acceptProjection(nextState);
  } catch (error) {
    failLocalDecision(context.uiState, "チャットの設定を閉じられませんでした。もう一度お試しください。");
    if (context.recoverCommandConflict(error)) {
      context.rerender();
      return;
    }
    context.rerender();
    context.reportError(error);
  }
}

function discardCurrentSessionSettings(
  state: DesktopViewState,
  context: ActionContext,
): void {
  const target = currentSessionSettingsTarget(state);
  const owner = context.uiState.sessionSettings.owner;
  if (
    target === null
    || owner === null
    || context.uiState.sessionSettings.activeMutation !== null
    || !sameSessionSettingsRootOwner(owner, target)
  ) return;
  clearSessionSettings(context.uiState.sessionSettings);
  reconcileSessionSettings(
    context.uiState.sessionSettings,
    target,
    sessionSettingsDraftFromProjection(state.session_settings),
  );
  context.rerender();
}

async function resetConfigDraft(context: ActionContext): Promise<void> {
  if (configMutationPending(context.uiState)) return;
  const current = context.getViewState();
  if (!current?.config_draft.discard_enabled) return;
  const values = context.prepareConfigSnapshot(current.config_target);
  if (!values) return;
  const request = beginConfigMutation(context.uiState, current.config_target);
  context.rerender();
  let state: DesktopWebState;
  try {
    state = await command<DesktopWebState>("reset_config_draft", {
      values,
      expectedTarget: request.target,
    });
  } catch (error) {
    const currentTarget = context.getViewState()?.config_target ?? null;
    const finished = finishConfigMutation(
      context.uiState,
      request,
      false,
      request.target,
      currentTarget,
    );
    if (context.recoverCommandConflict(error)) return;
    if (!finished) return;
    context.uiState.settingsActionFocusContinuation = {
      target: currentTarget ?? request.target,
      primaryAction: "discard-config-draft",
      fallbackAction: "close-overlay",
    };
    context.rerender();
    context.reportError(error);
    return;
  }
  if (!finishConfigMutation(
    context.uiState,
    request,
    true,
    state.config_target,
    context.getViewState()?.config_target ?? null,
  )) return;
  context.uiState.settingsActionFocusContinuation = {
    target: { ...state.config_target },
    primaryAction: "discard-config-draft",
    fallbackAction: "close-overlay",
  };
  context.acceptProjection(state);
}

async function requestSettingsClose(
  state: DesktopViewState,
  context: ActionContext,
): Promise<void> {
  if (
    configMutationPending(context.uiState)
    || !settingsCloseTargetStillMatches(state.config_target, state)
  ) return;
  if (!state.config_draft.dirty) {
    await context.mutate("close_overlay");
    return;
  }
  finishLocalDecision(context.uiState);
  context.uiState.pendingLocalConfirmation = {
    kind: "settings_close",
    expectedTarget: { ...state.config_target },
  };
  context.rerender();
}

async function confirmSettingsDiscardClose(context: ActionContext): Promise<void> {
  const pending = context.uiState.pendingLocalConfirmation;
  const current = context.getViewState();
  if (
    pending?.kind !== "settings_close"
    || context.uiState.localConfirmationDecisionPending
    || configMutationPending(context.uiState)
    || !current?.config_draft.dirty
    || !settingsCloseTargetStillMatches(pending.expectedTarget, current)
  ) return;
  const projection = context.getProjection();
  if (!projection || !settingsCloseTargetStillMatches(pending.expectedTarget, projection)) return;
  const values = projection.config_fields.map((field) => ({ key: field.key, text: field.value }));
  if (!beginLocalDecision(context.uiState, true)) return;
  const request = beginConfigMutation(context.uiState, pending.expectedTarget);
  context.rerender();

  let resetState: DesktopWebState;
  try {
    resetState = await command<DesktopWebState>("reset_config_draft", {
      values,
      expectedTarget: request.target,
    });
  } catch (error) {
    const currentTarget = context.getViewState()?.config_target ?? null;
    const finished = finishConfigMutation(
      context.uiState,
      request,
      false,
      request.target,
      currentTarget,
    );
    failLocalDecision(context.uiState, "変更を破棄できませんでした。入力内容を確認して、もう一度お試しください。");
    if (context.recoverCommandConflict(error)) {
      context.rerender();
      return;
    }
    if (!finished) {
      context.rerender();
      return;
    }
    context.rerender();
    context.reportError(error);
    return;
  }

  if (!settingsCloseTargetStillMatches(request.target, resetState)) {
    finishConfigMutation(
      context.uiState,
      request,
      false,
      request.target,
      context.getViewState()?.config_target ?? null,
    );
    failLocalDecision(context.uiState, "設定対象が変更されたため、Settingsを閉じませんでした。");
    context.rerender();
    return;
  }

  if (!finishConfigMutation(
    context.uiState,
    request,
    true,
    resetState.config_target,
    context.getViewState()?.config_target ?? null,
  )) {
    failLocalDecision(context.uiState, "設定対象が変更されたため、Settingsを閉じませんでした。");
    context.rerender();
    return;
  }

  const beforeLocalSettle = context.getViewState();
  if (!beforeLocalSettle || !settingsCloseTargetStillMatches(request.target, beforeLocalSettle)) {
    finishLocalDecision(context.uiState);
    context.uiState.pendingLocalConfirmation = null;
    context.rerender();
    return;
  }

  // Settle the local alertdialog in its own render. The modal return stacks then pop the
  // Settings layer before the Rust overlay close pops the shell layer in the following render.
  context.uiState.pendingLocalConfirmation = null;
  context.acceptProjection(resetState);
  await context.waitForInteractionIdle();

  const beforeClose = context.getViewState();
  if (!beforeClose || !settingsCloseTargetStillMatches(request.target, beforeClose)) {
    finishLocalDecision(context.uiState);
    context.rerender();
    return;
  }

  try {
    const closedState = await command<DesktopWebState>("close_overlay");
    finishLocalDecision(context.uiState);
    context.acceptProjection(closedState);
  } catch (error) {
    finishLocalDecision(context.uiState);
    context.uiState.settingsActionFocusContinuation = {
      target: { ...request.target },
      primaryAction: "close-overlay",
      fallbackAction: null,
    };
    if (context.recoverCommandConflict(error)) return;
    context.rerender();
    context.reportError(error);
  }
}

async function runSessionRowMutation(
  name: string,
  state: DesktopWebState,
  context: ActionContext,
  payload: ActionPayload,
): Promise<void> {
  const index = targetSessionIndex(state, payload);
  const args = rowMutationArgs(state, index, state.session_rows[index]?.session_id);
  if (!args) return;
  if (name === "interrupt_session") {
    const expectedStopTarget = state.session_rows[index]?.interrupt_target ?? null;
    if (!expectedStopTarget) return;
    await context.mutate(name, { ...args, expectedStopTarget });
    return;
  }
  await context.mutate(name, args);
}

async function runTurnPageMutation(
  name: "load_previous_turn_page" | "load_next_turn_page",
  state: DesktopWebState,
  context: ActionContext,
): Promise<void> {
  const index = state.selected_session_index;
  const args = rowMutationArgs(state, index, state.session_rows[index]?.session_id);
  if (args) {
    await context.mutate(name, { ...args, expectedOffset: state.turn_page_offset });
  }
}

function canSubmit(state: DesktopWebState): boolean {
  return state.can_submit;
}

function sideChatCommandTarget(state: DesktopWebState): {
  ownerSessionId: string;
  chatId: string;
  expectedGeneration: string;
} | null {
  const ownerSessionId = sideChatOwnerSessionId(state);
  const chatId = state.side_chat.chat_id;
  if (!ownerSessionId || !chatId) return null;
  return { ownerSessionId, chatId, expectedGeneration: state.side_chat.generation };
}

async function loadSideChatModels(state: DesktopWebState, context: ActionContext): Promise<void> {
  const request = beginSideChatCatalogLoad(context.uiState, state);
  if (!request) return;
  context.rerender();
  try {
    const result = await context.loadSideChatModels({
      baseUrl: request.baseUrl,
      providerProfile: request.providerProfile,
      apiKeyEnv: request.apiKeyEnv,
      expectedConfigGeneration: request.configGeneration,
    });
    const settlement = finishSideChatCatalogLoad(
      context.uiState,
      context.getProjection(),
      request,
      result,
    );
    if (settlement.localStateChanged) {
      context.rerender();
    }
  } catch (error) {
    context.recoverCommandConflict(error);
    const settlement = failSideChatCatalogLoad(
      context.uiState,
      context.getProjection(),
      request,
      sideChatCatalogErrorMessage(error),
    );
    if (settlement.localStateChanged) {
      context.rerender();
    }
  }
}

function sideChatCatalogErrorMessage(error: unknown): string {
  if (typeof error === "string") return error;
  if (error && typeof error === "object" && "message" in error) {
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string") return message;
  }
  return "モデル一覧を読み込めませんでした。";
}

async function ensureSideChatConfigured(
  state: DesktopViewState,
  context: ActionContext,
): Promise<DesktopViewState | null> {
  const ownerSessionId = sideChatOwnerSessionId(state);
  if (!ownerSessionId || !sideChatOperationsOpen(context.uiState)) return null;
  if (state.side_chat.configured) return state;
  if (sideChatMutationPending(context.uiState, ownerSessionId)) return null;
  context.uiState.sideChatMutations.set(ownerSessionId, {
    kind: "ensure",
    chatId: null,
    generation: state.side_chat.generation,
  });
  context.rerender();
  try {
    await context.mutate("ensure_side_chat", {
      ownerSessionId,
      expectedConfigGeneration: state.config_target.configGeneration,
    });
  } finally {
    context.uiState.sideChatMutations.delete(ownerSessionId);
  }
  const refreshed = context.getViewState();
  if (
    !refreshed
    || sideChatOwnerSessionId(refreshed) !== ownerSessionId
    || !refreshed.side_chat.configured
  ) return null;
  return refreshed;
}

async function showSideChatPane(state: DesktopViewState, context: ActionContext): Promise<void> {
  const current = await ensureSideChatConfigured(state, context);
  if (!current) {
    context.rerender();
    return;
  }
  if (!openSideChatPane(context.uiState, current)) return;
  sideChatDraftForState(context.uiState, current);
  context.rerender();
}

async function submitSideChat(state: DesktopWebState, context: ActionContext): Promise<void> {
  const initialTarget = sideChatCommandTarget(state);
  const initialDraft = sideChatDraftForState(context.uiState, state);
  if (
    !initialTarget
    || !initialDraft
    || !sideChatOperationsOpen(context.uiState)
    || state.side_chat.deleting
    || !state.side_chat.can_send
    || context.uiState.sideChatDeleteConfirmation !== null
    || sideChatMutationPending(context.uiState, initialTarget.ownerSessionId)
  ) return;
  if (!initialDraft.text.trim()) return;
  if (initialDraft.saveTimer !== null) {
    window.clearTimeout(initialDraft.saveTimer);
    initialDraft.saveTimer = null;
  }
  context.uiState.sideChatMutations.set(initialTarget.ownerSessionId, {
    kind: "send",
    chatId: initialTarget.chatId,
    generation: initialTarget.expectedGeneration,
  });
  context.rerender();

  if (initialDraft.savePromise) await initialDraft.savePromise;

  const ready = context.getProjection();
  const target = ready ? sideChatCommandTarget(ready) : null;
  const draft = ready ? sideChatDraftForState(context.uiState, ready) : null;
  if (
    !ready
    || !target
    || !draft
    || target.ownerSessionId !== initialTarget.ownerSessionId
    || target.chatId !== initialTarget.chatId
    || target.expectedGeneration !== initialTarget.expectedGeneration
    || !sideChatOperationsOpen(context.uiState)
    || ready.side_chat.deleting
    || !ready.side_chat.can_send
  ) {
    context.uiState.sideChatMutations.delete(initialTarget.ownerSessionId);
    context.rerender();
    return;
  }
  const text = draft.text.trim();
  if (!text) {
    context.uiState.sideChatMutations.delete(initialTarget.ownerSessionId);
    context.rerender();
    return;
  }
  const revision = draft.revision;
  const expectedDraftRevision = draft.persistedRevision;
  const quote = draft.pendingQuote;
  await context.mutate("submit_side_chat", {
    ...target,
    expectedDraftRevision,
    expectedOwnerAppendPosition: ready.side_chat.context_as_of_append_position,
    quote,
    text,
  });
  context.uiState.sideChatMutations.delete(target.ownerSessionId);
  const current = context.getProjection();
  const currentDraft = current ? sideChatDraftForState(context.uiState, current) : null;
  const accepted = current?.side_chat.owner_session_id === target.ownerSessionId
    && current.side_chat.chat_id === target.chatId
    && current.side_chat.generation !== target.expectedGeneration;
  if (accepted && currentDraft && current) {
    const projectedQuote = sideChatPendingQuoteFromProjection(current.side_chat.draft_quote);
    currentDraft.persistedText = current.side_chat.draft_text;
    currentDraft.persistedQuote = projectedQuote;
    currentDraft.persistedRevision = current.side_chat.draft_revision;
    if (currentDraft.revision === revision) {
      currentDraft.text = "";
      currentDraft.pendingQuote = null;
    }
  } else if (
    currentDraft
    && current
    && current.side_chat.owner_session_id === target.ownerSessionId
    && current.side_chat.chat_id === target.chatId
    && current.side_chat.draft_revision !== expectedDraftRevision
  ) {
    currentDraft.persistedText = current.side_chat.draft_text;
    currentDraft.persistedQuote = sideChatPendingQuoteFromProjection(current.side_chat.draft_quote);
    currentDraft.persistedRevision = current.side_chat.draft_revision;
  }
  context.rerender();
}

async function quoteSelectionToSideChat(
  state: DesktopViewState,
  context: ActionContext,
  quote: SideChatPendingQuote | null | undefined,
  quoteOwnerSessionId: string | null | undefined,
): Promise<void> {
  const ownerSessionId = sideChatOwnerSessionId(state);
  if (
    !quote
    || !ownerSessionId
    || quoteOwnerSessionId !== ownerSessionId
    || state.side_chat.deleting
    || !sideChatOperationsOpen(context.uiState)
    || quote.sourceAppendPosition !== state.side_chat.context_as_of_append_position
  ) return;

  const current = await ensureSideChatConfigured(state, context);
  const draft = current ? sideChatDraftForState(context.uiState, current) : null;
  if (
    !current
    || !draft
    || sideChatOwnerSessionId(current) !== ownerSessionId
    || !current.side_chat.configured
    || current.side_chat.deleting
    || !sideChatOperationsOpen(context.uiState)
    || quote.sourceAppendPosition !== current.side_chat.context_as_of_append_position
  ) {
    context.rerender();
    return;
  }

  appendQuoteToSideChatDraft(draft, quote);
  openSideChatPane(context.uiState, current);
  context.rerender();
  await persistSideChatDraft(current, context);
}

export async function persistSideChatDraft(
  state: DesktopWebState,
  context: ActionContext,
): Promise<void> {
  const ownerSessionId = sideChatOwnerSessionId(state);
  const chatId = state.side_chat.chat_id;
  const draft = sideChatDraftForState(context.uiState, state);
  if (
    !ownerSessionId
    || !chatId
    || !draft
    || !sideChatOperationsOpen(context.uiState)
    || draft.chatId !== chatId
    || state.side_chat.deleting
  ) return;
  draft.saveTimer = null;
  if (draft.saveInFlight) {
    draft.saveQueued = true;
    if (draft.savePromise) await draft.savePromise;
    return;
  }
  if (!sideChatDraftIsDirty(draft)) return;

  draft.saveInFlight = true;
  draft.saveQueued = false;
  const savePromise = persistSideChatDraftLoop(ownerSessionId, chatId, draft, context);
  draft.savePromise = savePromise;
  try {
    await savePromise;
  } finally {
    if (draft.savePromise === savePromise) draft.savePromise = null;
    draft.saveInFlight = false;
    draft.saveQueued = false;
  }
}

async function persistSideChatDraftLoop(
  ownerSessionId: string,
  chatId: string,
  draft: NonNullable<ReturnType<typeof sideChatDraftForState>>,
  context: ActionContext,
): Promise<void> {
  while (sideChatDraftIsDirty(draft)) {
    // Keep the save owner while IME/keyboard input is active, then read the confirmed draft
    // and revalidate its target. Composition candidates must not become durable edits.
    await context.waitForInteractionIdle();
    const currentBeforeSave = context.getProjection();
    if (
      !currentBeforeSave
      || !sideChatOperationsOpen(context.uiState)
      || currentBeforeSave.side_chat.deleting
      || sideChatOwnerSessionId(currentBeforeSave) !== ownerSessionId
      || currentBeforeSave.side_chat.chat_id !== chatId
    ) return;

    const text = draft.text;
    const quote = draft.pendingQuote;
    const localRevision = draft.revision;
    const expectedDraftRevision = draft.persistedRevision;
    draft.saveQueued = false;
    await context.mutate("save_side_chat_draft", {
      ownerSessionId,
      chatId,
      expectedDraftRevision,
      text,
      quote,
    });

    // A successful mutation may still be deferred by a new input interaction. Do not release
    // single-flight or reuse its CAS revision until that receipt reaches getProjection().
    await context.waitForInteractionIdle();
    const current = context.getProjection();
    const sameTarget = current?.side_chat.owner_session_id === ownerSessionId
      && current.side_chat.chat_id === chatId;
    // `mutate` deliberately accepts a typed conflict projection without throwing it back to this
    // local owner. A changed server revision alone can therefore mean that another process won the
    // CAS. Only acknowledge this write when both durable draft owners are exactly the values we
    // submitted; otherwise retain the user's local edit for an explicit retry.
    const projectedQuote = current === null
      ? null
      : sideChatPendingQuoteFromProjection(current.side_chat.draft_quote);
    const settled = sameTarget
      && current !== null
      && current.side_chat.draft_text === text
      && sameSideChatPendingQuote(projectedQuote, quote);
    if (settled && current) {
      draft.persistedText = current.side_chat.draft_text;
      draft.persistedQuote = projectedQuote;
      draft.persistedRevision = current.side_chat.draft_revision;
      if (draft.revision === localRevision) {
        draft.text = current.side_chat.draft_text;
        draft.pendingQuote = projectedQuote;
      }
    } else if (
      sameTarget
      && current
      && current.side_chat.draft_revision !== expectedDraftRevision
    ) {
      // Preserve the losing local edit, but rebase its durable CAS owner. We intentionally do not
      // auto-retry here: the next user edit/blur is the explicit decision to save over the value
      // observed from another process.
      draft.persistedText = current.side_chat.draft_text;
      draft.persistedQuote = projectedQuote;
      draft.persistedRevision = current.side_chat.draft_revision;
    }
    const followUpRequired = settled
      && (draft.saveQueued || draft.revision !== localRevision)
      && sideChatDraftIsDirty(draft);
    if (!followUpRequired) return;
  }
}

async function cancelSideChat(state: DesktopWebState, context: ActionContext): Promise<void> {
  const target = sideChatCommandTarget(state);
  if (
    !target
    || !sideChatOperationsOpen(context.uiState)
    || state.side_chat.deleting
    || !state.side_chat.can_cancel
    || context.uiState.sideChatDeleteConfirmation !== null
    || sideChatMutationPending(context.uiState, target.ownerSessionId)
  ) return;
  context.uiState.sideChatMutations.set(target.ownerSessionId, {
    kind: "cancel",
    chatId: target.chatId,
    generation: target.expectedGeneration,
  });
  context.rerender();
  await context.mutate("cancel_side_chat", target);
  context.uiState.sideChatMutations.delete(target.ownerSessionId);
  context.rerender();
}

function requestDeleteSideChat(state: DesktopWebState, context: ActionContext): void {
  const target = sideChatCommandTarget(state);
  if (
    !target
    || !sideChatOperationsOpen(context.uiState)
    || state.side_chat.deleting
    || sideChatMutationPending(context.uiState, target.ownerSessionId)
  ) return;
  context.uiState.sideChatDeleteConfirmation = target;
  context.rerender();
}

function cancelDeleteSideChat(state: DesktopWebState, context: ActionContext): void {
  const confirmation = context.uiState.sideChatDeleteConfirmation;
  if (
    !sideChatDeleteConfirmationStillTargets(confirmation, state)
    || !sideChatOperationsOpen(context.uiState)
    || sideChatMutationPending(context.uiState, confirmation?.ownerSessionId ?? null)
  ) return;
  context.uiState.sideChatDeleteConfirmation = null;
  context.rerender();
}

async function confirmDeleteSideChat(state: DesktopWebState, context: ActionContext): Promise<void> {
  const confirmation = context.uiState.sideChatDeleteConfirmation;
  const currentTarget = sideChatCommandTarget(state);
  if (
    !confirmation
    || !currentTarget
    || !sideChatOperationsOpen(context.uiState)
    || state.side_chat.deleting
    || confirmation.ownerSessionId !== currentTarget.ownerSessionId
    || confirmation.chatId !== currentTarget.chatId
    || confirmation.expectedGeneration !== currentTarget.expectedGeneration
    || sideChatMutationPending(context.uiState, confirmation.ownerSessionId)
  ) return;
  context.uiState.sideChatMutations.set(confirmation.ownerSessionId, {
    kind: "delete",
    chatId: confirmation.chatId,
    generation: confirmation.expectedGeneration,
  });
  context.rerender();
  try {
    await context.mutate("delete_side_chat", { ...confirmation });
  } finally {
    context.uiState.sideChatMutations.delete(confirmation.ownerSessionId);
    context.rerender();
  }
  const current = context.getProjection();
  const exactTargetStillProjected = current?.side_chat.owner_session_id === confirmation.ownerSessionId
    && current.side_chat.chat_id === confirmation.chatId;
  const deletionAccepted = current !== null
    && sideChatOwnerSessionId(current) === confirmation.ownerSessionId
    && (current.side_chat.deleting || !exactTargetStillProjected);
  if (
    !current
    || current.side_chat.deleting
    || current.side_chat.owner_session_id !== confirmation.ownerSessionId
    || current.side_chat.chat_id !== confirmation.chatId
  ) {
    context.uiState.sideChatDeleteConfirmation = null;
    if (
      !current
      || current.side_chat.owner_session_id !== confirmation.ownerSessionId
      || current.side_chat.chat_id !== confirmation.chatId
    ) {
      context.uiState.sideChatDrafts.delete(confirmation.ownerSessionId);
    }
  }
  if (deletionAccepted) showOutputPane(context.uiState);
  context.rerender();
}

const ACTION_DEFINITIONS = [
  { id: "edit-local-message", label: "送信済みの依頼を編集", enabled: (state, payload, model) => localRevisionActionEnabled(state, model.local.localMessageEdit.pending, payload.value),
    run: (_state, context, payload) => prepareLocalMessageEdit(context, payload.value) },
  {
    id: "send",
    label: "送信",
    shortcut: "Ctrl+Enter",
    palette: true,
    enabled: (state, _payload, model) => state.hub_project_open === true
      ? sharedWorkActionEnabled(model.local.sharedWork, model.local.sharedWork.projection?.detail ? "continue" : "submit", "") : canSubmit(state) && !receiverBlocksLocalSend(model.local.deviceNetwork),
    run: (state, context) => state.hub_project_open === true
      ? sharedWorkAction(context, context.uiState.sharedWork.projection?.detail ? "continue" : "submit") : state.confirmation_visible && !state.confirmation?.remote ? (async () => {
          const local = context.uiState;
          const entry = local.permissionInput;
          if (!entry || entry.id !== state.confirmation_id || entry.owner !== local.drafts.composerOwner || !state.draft_prompt.trim()
            || local.permissionDecision?.phase === "submitting") return;
          entry.held.push(state.draft_prompt);
          local.drafts.prompt = "";
          local.drafts.composerRevision++;
          local.focusPromptAfterRender = true;
          context.rerender(true);
        })() : context.mutate("submit_prompt", {
      text: state.draft_prompt,
      expectedTarget: draftMutationTarget(state),
      expectedRunTarget: state.run_target,
    }),
  },
  {
    id: "cancel-run",
    label: "実行停止",
    palette: true,
    enabled: (state, _payload, model) => state.hub_project_open !== true && runCanBeCancelled(state)
      && model.local.modal.permissionDecision?.phase !== "submitting",
    run: (state, context) => context.submitRunStop(state),
  },
  {
    id: "refresh",
    label: "更新",
    menu: "view",
    palette: true,
    enabled: always,
    run: (state, context) => state.hub_project_open === true ? sharedWorkAction(context, "refresh") : context.mutate("refresh_desktop"),
  },
  {
    id: "new-chat",
    label: "新しいチャット",
    shortcut: "Ctrl+N",
    menu: "file",
    palette: true,
    enabled: (state, payload, model) => state.hub_project_open === true && payload.value !== "local" ? sharedWorkActionEnabled(model.local.sharedWork, "new-conversation", "") : navigationIsIdle(state),
    run: (state, context, payload) => state.hub_project_open === true && payload.value !== "local" ? sharedWorkAction(context, "new_conversation") : context.mutate(
      "new_chat",
      undefined,
      payload.activationSource,
    ),
  },
  {
    id: "show-command-palette",
    label: "コマンドパレット",
    shortcut: "Ctrl+K",
    menu: "edit",
    palette: true,
    enabled: always,
    run: (_state, context) => context.mutate("show_command_palette"),
  },
  {
    id: "show-provider",
    label: "AIの接続設定",
    menu: "view",
    palette: true,
    enabled: (state) => state.config_draft.external_owner_mutation_open,
    run: (_state, context) => context.mutate("show_provider_editor"),
  },
  {
    id: "show-config",
    label: "設定",
    menu: "view",
    palette: true,
    enabled: always,
    run: (_state, context) => context.mutate("show_config_editor"),
  },
  { id: "show-hub", label: "moyAI Hub", menu: "view", palette: true, enabled: always, run: (_state, context) => openHub(context) },
  { id: "show-shared-work", label: "Hubのプロジェクト", menu: "view", palette: true, enabled: always, run: (_state, context) => openSharedWork(context) },
  { id: "open-hub-project", label: "Hubのプロジェクトを開く", enabled: (state, payload, model) => navigationIsIdle(state) && !model.local.sharedWork.pending && !model.local.sharedWork.conceal && !model.local.sharedWork.projection?.projects_stale && Boolean(model.local.sharedWork.projection?.principal && model.local.sharedWork.projection.projects.some(row => row.id === payload.value)), run: (_state, context, payload) => openHubProject(context, payload.value) },
  { id: "shared-request-leave-project", label: "プロジェクトから離脱", enabled: (state, payload, model) => state.overlay === "none" && sharedWorkActionEnabled(model.local.sharedWork, "leave-project", payload.value), run: (_state, context, payload) => requestSharedConfirmation(context, "leave_project", payload.value) },
  { id: "shared-request-delete-conversation", label: "共有チャットを削除", enabled: (state, payload, model) => state.hub_project_open === true && sharedWorkActionEnabled(model.local.sharedWork, "request-delete-conversation", payload.value), run: (_state, context, payload) => requestSharedConfirmation(context, "delete_conversation", payload.value) },
  { id: "shared-confirm-confirmation", label: "共有操作を確認", enabled: (_state, _payload, model) => Boolean(model.local.sharedWork.confirmation && !model.local.sharedWork.pending), run: (_state, context) => confirmSharedConfirmation(context) },
  { id: "shared-cancel-confirmation", label: "確認を取り消す", enabled: (_state, _payload, model) => Boolean(model.local.sharedWork.confirmation && !model.local.sharedWork.pending), run: (_state, context) => cancelSharedConfirmation(context) },
  { id: "shared-select-conversation", label: "共有チャットを開く", enabled: (state, payload, model) => state.hub_project_open === true && sharedWorkActionEnabled(model.local.sharedWork, "select-conversation", payload.value), run: (_state, context, payload) => sharedWorkAction(context, "select_conversation", payload.value) },
  { id: "shared-start-rename-conversation", label: "共有チャット名を変更", enabled: (state, payload, model) => state.hub_project_open === true && sharedWorkActionEnabled(model.local.sharedWork, "rename-conversation", payload.value), run: (_state, context, payload) => startSharedRename(context, payload.value) },
  { id: "shared-save-rename-conversation", label: "共有チャット名を保存", enabled: (state, _payload, model) => state.hub_project_open === true && sharedWorkActionEnabled(model.local.sharedWork, "save-rename-conversation", ""), run: (_state, context) => saveSharedRename(context) },
  { id: "shared-cancel-rename-conversation", label: "名前の変更を取り消す", enabled: (_state, _payload, model) => Boolean(model.local.sharedWork.editingConversationId), run: (_state, context) => cancelSharedRename(context) },
  { id: "shared-start-revise", label: "送信済みの依頼を編集", enabled: (state, payload, model) => state.hub_project_open === true && sharedWorkActionEnabled(model.local.sharedWork, "start-revise", payload.value), run: (_state, context, payload) => startSharedRevision(context, payload.value) },
  { id: "shared-save-revise", label: "編集した依頼を再送", enabled: (state, _payload, model) => state.hub_project_open === true && sharedWorkActionEnabled(model.local.sharedWork, "save-revise", ""), run: (_state, context) => saveSharedRevision(context) },
  { id: "shared-cancel-revise", label: "依頼の編集を取り消す", enabled: (_state, _payload, model) => Boolean(model.local.sharedWork.editingJobId), run: (_state, context) => cancelSharedRevision(context) },
  { id: "receiver-stop", label: "このPCの受信作業を停止", enabled: (_state, payload, model) => receiverStopEnabled(model.local.deviceNetwork, payload.value), run: (_state, context, payload) => stopReceiverAttempt(context, payload.value) },
  { id: "receiver-service-stop", label: "このPCのアプリを停止", enabled: (_state, payload, model) => receiverServiceStopEnabled(model.local.deviceNetwork, payload.value), run: (_state, context, payload) => stopReceiverService(context, payload.value) },
  { id: "origin-stop-apps", label: "この会話の起動中のアプリを停止", enabled: (state, _payload, model) => !state.hub_project_open && originAppsStopEnabled(model.local.deviceNetwork), run: (_state, context) => stopOriginApps(context) },
  { id: "origin-stop-all", label: "この会話の実行をすべて停止", enabled: (state, _payload, model) => !state.hub_project_open && originAllStopEnabled(model.local.deviceNetwork), run: (_state, context) => stopOriginAll(context) },
  ...["refresh", "open-management", "new-conversation", "detail", "retry-submission", "cancel", "stop-service", "stop-conversation", "next-environments", "reconnect", "import", "approve", "deny", "stop", "reconfirm-approval", "prepare-sample", "upload-inputs", "remove-input", "save-asset", "import-asset", "transcript-next", "history-next", "inbox-open", "inbox-next", "inbox-latest"].map(kind => ({
    id: `shared-${kind}`, label: "共有仕事の操作",
    enabled: (state: DesktopViewState, payload: ActionPayload, model: DesktopRenderModel) => state.hub_project_open === true && sharedWorkActionEnabled(model.local.sharedWork, kind, payload.value),
    run: (_state: DesktopViewState, context: ActionContext, payload: ActionPayload) => sharedWorkAction(context, kind.replaceAll("-", "_"), payload.value),
  })),
  {
    id: "bind-project-folder",
    label: "プロジェクトの作業フォルダーを選択",
    enabled: (state, payload, model) => state.overlay === "hub"
      && projectFolderBindingEnabled(model.local.deviceNetwork, payload.value),
    run: (_state, context, payload) => bindProjectFolder(context, payload.value),
  },
  { id: "request-execution-project-leave", label: "実行専用PCをプロジェクトから離脱", enabled: (state, payload, model) => state.overlay === "hub"
    && executionProjectLeaveEnabled(model.local.deviceNetwork, payload.value, model.local.sharedWork.projection?.leave_pending_project_id),
    run: (_state, context, payload) => requestExecutionProjectLeave(context, payload.value) },
  { id: "confirm-execution-project-leave", label: "実行専用PCの離脱を確定", enabled: (state, _payload, model) => state.overlay === "hub"
    && Boolean(model.local.deviceNetwork.executionLeaveConfirmation
      && executionProjectLeaveEnabled(model.local.deviceNetwork,
        model.local.deviceNetwork.executionLeaveConfirmation.projectId, model.local.sharedWork.projection?.leave_pending_project_id)),
    run: (_state, context) => confirmExecutionProjectLeave(context) },
  { id: "cancel-execution-project-leave", label: "実行専用PCの離脱を取り消す", enabled: (state, _payload, model) => state.overlay === "hub"
    && Boolean(model.local.deviceNetwork.executionLeaveConfirmation && !model.local.deviceNetwork.executionPending),
    run: (_state, context) => cancelExecutionProjectLeave(context) },
  { id: "hub-tab-devices", label: "HubのPCの接続", enabled: (state, _payload, model) => state.overlay === "hub" && !model.local.hub.pending && !model.local.deviceNetwork.pending, run: (_state, context) => selectHubTab(context, "devices") },
  ...["prepare", "enable", "pause", "resume", "install-autostart", "remove-autostart", "reconcile"].map(kind => ({
    id: `device-execution-${kind}`, label: "このPCの実行設定",
    enabled: (state: DesktopViewState, payload: ActionPayload, model: DesktopRenderModel) => state.overlay === "hub" && deviceExecutionActionEnabled(model.local.deviceNetwork, kind, payload.value),
    run: (_state: DesktopViewState, context: ActionContext, payload: ActionPayload) => deviceExecutionAction(context, kind, payload.value),
  })),
  { id: "hub-tab-models", label: "Hubのモデル割当", enabled: (state, _payload, model) => state.overlay === "hub" && !model.local.hub.pending && !model.local.deviceNetwork.pending, run: (_state, context) => selectHubTab(context, "models") },
  { id: "device-network-import", label: "Hub共通設定を読み込む", enabled: (state, _payload, model) => state.overlay === "hub" && !model.local.deviceNetwork.pending && Boolean(model.local.deviceNetwork.projection), run: (_state, context) => importDeviceNetwork(context) },
  { id: "device-network-refresh", label: "端末ネットワークを更新", enabled: (state, _payload, model) => state.overlay === "hub" && !model.local.deviceNetwork.pending, run: (_state, context) => refreshDeviceNetwork(context) },
  { id: "device-network-diagnose-hub", label: "Hubへの接続を診断", enabled: (state, _payload, model) => state.overlay === "hub" && deviceCanDiagnose(model.local.deviceNetwork, "hub"), run: (_state, context) => diagnoseDeviceNetwork(context, "hub") },
  { id: "device-network-diagnose-gateway", label: "このPCからHubのAIへの接続を診断", enabled: (state, _payload, model) => state.overlay === "hub" && deviceCanDiagnose(model.local.deviceNetwork, "gateway"), run: (_state, context) => diagnoseDeviceNetwork(context, "gateway") },
  { id: "device-network-join", label: "参加申請を再試行", enabled: (state, _payload, model) => state.overlay === "hub" && deviceCanJoin(model.local.deviceNetwork), run: (_state, context) => joinDeviceNetwork(context) },
  { id: "device-network-reset", label: "接続設定をリセット", enabled: (state, _payload, model) => ["hub", "config"].includes(state.overlay) && !model.local.deviceNetwork.pending && Boolean(model.local.deviceNetwork.projection && model.local.deviceNetwork.resetConfirmed), run: (_state, context) => resetDeviceNetwork(context) },
  { id: "device-network-delete-peer", label: "保存済み利用先を削除", enabled: (state, payload, model) => state.overlay === "hub" && !model.local.deviceNetwork.pending && Boolean(payload.value && model.local.deviceNetwork.deletePeerKey === payload.value), run: (_state, context, payload) => deleteSavedDevicePeer(context, payload.value ?? "") },
  { id: "device-network-leave", label: "Hub接続を一時解除", enabled: (state, _payload, model) => state.overlay === "hub" && !model.local.deviceNetwork.pending && Boolean(model.local.deviceNetwork.projection?.can_leave && model.local.deviceNetwork.leaveConfirmed), run: (_state, context) => leaveDeviceNetwork(context) },
  { id: "show-mcp-history", label: "MCP履歴", menu: "view", palette: true, enabled: always, run: (_state, context) => openMcpHistory(context) },
  { id: "show-mcp-execution-history", label: "MCP実行履歴", enabled: always, run: (_state, context) => openMcpHistory(context, "execution") },
  { id: "mcp-history-direction", label: "MCP履歴の種類を選択", enabled: (state, payload) => state.overlay === "mcp_history" && (payload.value === "instruction" || payload.value === "execution"), run: (_state, context, payload) => selectMcpHistoryDirection(context, payload.value) },
  { id: "mcp-history-select", label: "MCP履歴の詳細を表示", enabled: (state, payload, model) => state.overlay === "mcp_history" && model.local.mcpHistory.rows.some(row => row.id === payload.value && row.direction === model.local.mcpHistory.direction), run: (_state, context, payload) => selectMcpHistory(context, payload.value) },
  { id: "mcp-history-refresh", label: "MCP履歴を更新", enabled: (state, _payload, model) => state.overlay === "mcp_history" && !model.local.mcpHistory.listPending && !model.local.mcpHistory.detailPending && model.local.mcpHistory.operation !== "stop", run: (_state, context) => reloadMcpHistory(context) },
  { id: "mcp-history-next", label: "MCP履歴の次のページ", enabled: (state, _payload, model) => state.overlay === "mcp_history" && !model.local.mcpHistory.listPending && model.local.mcpHistory.nextOffset !== null, run: (_state, context) => pageMcpHistory(context, true) },
  { id: "mcp-history-previous", label: "MCP履歴の前のページ", enabled: (state, _payload, model) => state.overlay === "mcp_history" && !model.local.mcpHistory.listPending && model.local.mcpHistory.previousOffsets.length > 0, run: (_state, context) => pageMcpHistory(context, false) },
  { id: "mcp-history-export", label: "MCP履歴をMarkdownで保存", enabled: (state, _payload, model) => state.overlay === "mcp_history" && !model.local.mcpHistory.operation && Boolean(selectedMcpHistoryRow(model.local.mcpHistory)), run: (_state, context) => operateMcpHistory(context, "export") },
  { id: "mcp-history-stop", label: "MCPタスクの停止を要求", enabled: (state, _payload, model) => state.overlay === "mcp_history" && !model.local.mcpHistory.operation && Boolean(selectedMcpHistoryRow(model.local.mcpHistory)?.can_stop), run: (_state, context) => operateMcpHistory(context, "stop") },
  { id: "hub-refresh", label: "Hubの最新情報を取得", enabled: (state, _payload, model) => ["hub", "config"].includes(state.overlay) && !model.local.hub.pending, run: (_state, context) => refreshHub(context) },
  { id: "hub-save-main", label: "メインチャットのHubモデルを保存", enabled: (state, _payload, model) => ["hub", "config"].includes(state.overlay) && hubCanSave(model.local.hub, "main"), run: (_state, context) => saveHubReview(context, "main") },
  { id: "hub-save-side", label: "サイドチャットのHubモデルを保存", enabled: (state, _payload, model) => ["hub", "config"].includes(state.overlay) && hubCanSave(model.local.hub, "side_chat"), run: (_state, context) => saveHubReview(context, "side_chat") },
  { id: "hub-save-approve", label: "ApproveのHubモデルを保存", enabled: (state, _payload, model) => ["hub", "config"].includes(state.overlay) && hubCanSave(model.local.hub, "approve"), run: (_state, context) => saveHubReview(context, "approve") },
  {
    id: "show-session-settings",
    label: "このチャットの設定",
    palette: true,
    enabled: (state) => !state.hub_project_open && state.session_settings?.available === true
      && state.session_settings.target !== null
      && (state.overlay !== "config" || !state.config_draft.dirty),
    run: (_state, context) => context.mutate("show_session_settings"),
  },
  {
    id: "initial-setup-next",
    label: "次へ",
    enabled: (state, _payload, model) => startupSetupRequired(state)
      && state.overlay === "initial_setup"
      && state.startup.setup_target !== null
      && model.local.initialSetup.step !== "finish"
      && !model.local.initialSetup.finishPending
      && model.local.initialSetup.auxiliaryPendingKind === null
      && !model.local.configMutationPending
      && validateInitialSetupStep(
        model.local.initialSetup.step,
        state.config_fields,
        currentConfigValues(state),
      ).ok,
    run: (state, context) => moveInitialSetupForward(state, context),
  },
  ...(["personal", "execution", "team", "hosting"] as const).map((purpose) => ({
    id: `initial-setup-${purpose}`,
    label: ({ personal: "自分のPCで使う", execution: "チームの仕事をこのPCで実行する", team: "チームに参加する", hosting: "チーム環境を用意する" })[purpose],
    enabled: (state: DesktopViewState, _payload: ActionPayload, model: DesktopRenderModel) => startupSetupRequired(state)
      && state.overlay === "initial_setup" && state.startup.setup_target !== null
      && model.local.initialSetup.step === "start" && !model.local.initialSetup.finishPending
      && model.local.initialSetup.auxiliaryPendingKind === null && !model.local.configMutationPending,
    run: (state: DesktopViewState, context: ActionContext) => chooseInitialSetupPurpose(state, context, purpose),
  })),
  {
    id: "initial-setup-back",
    label: "前へ",
    enabled: (state, _payload, model) => startupSetupRequired(state)
      && state.overlay === "initial_setup"
      && model.local.initialSetup.step !== "start"
      && !model.local.initialSetup.finishPending
      && model.local.initialSetup.auxiliaryPendingKind === null
      && !model.local.configMutationPending,
    run: (state, context) => moveInitialSetupBack(state, context),
  },
  {
    id: "finish-initial-setup",
    label: "設定を保存してmoyAIを開く",
    enabled: (state, _payload, model) => startupSetupRequired(state)
      && state.overlay === "initial_setup"
      && state.startup.setup_target !== null
      && model.local.initialSetup.step === "finish"
      && !model.local.initialSetup.finishPending
      && model.local.initialSetup.auxiliaryPendingKind === null
      && !model.local.configMutationPending
      && validateInitialSetupStep(
        "finish",
        state.config_fields,
        currentConfigValues(state),
      ).ok,
    run: (state, context) => finishInitialSetupFlow(state, context),
  },
  {
    id: "apply-session-settings",
    label: "このチャットに適用",
    enabled: (state, _payload, model) => state.overlay === "session_settings"
      && state.session_settings?.target != null
      && model.local.sessionSettings.availability.enabled
      && !model.local.sessionSettings.mutationPending
      && !model.local.configMutationPending,
    run: (state, context) => applySessionSettings(state, context),
  },
  {
    id: "discard-session-settings",
    label: "チャットの設定の変更を破棄",
    enabled: (state, _payload, model) => state.overlay === "session_settings"
      && state.session_settings?.target != null
      && model.local.sessionSettings.dirty
      && !model.local.sessionSettings.mutationPending,
    run: (state, context) => discardCurrentSessionSettings(state, context),
  },
  {
    id: "open-preferences-from-session-settings",
    label: "共通設定を開く",
    enabled: (state, _payload, model) => state.overlay === "session_settings"
      && !model.local.sessionSettings.dirty
      && !model.local.sessionSettings.mutationPending,
    run: (_state, context) => context.mutate("show_config_editor"),
  },
  {
    id: "show-shortcuts",
    label: "ショートカット",
    menu: "help",
    palette: true,
    enabled: always,
    run: (_state, context) => context.mutate("show_shortcuts"),
  },
  {
    id: "show-about",
    label: "moyAIについて",
    menu: "help",
    palette: true,
    enabled: always,
    run: (_state, context) => context.mutate("show_about"),
  },
  {
    id: "create-project-from-picker",
    label: "プロジェクトを追加",
    menu: "file",
    palette: true,
    enabled: navigationIsIdle,
    run: (_state, context) => context.mutate("create_project_from_picker"),
  },
  {
    id: "open-workspace-folder",
    label: "現在のフォルダーを開く",
    menu: "file",
    palette: true,
    enabled: (state) => !state.hub_project_open,
    run: (_state, context) => runWithoutRender("open_workspace_folder", context),
  },
  {
    id: "show-workspace-picker",
    label: "作業フォルダーを切り替える",
    palette: true,
    enabled: navigationIsIdle,
    run: (_state, context) => context.mutate("show_workspace_picker"),
  },
  {
    id: "enhance-prompt",
    label: "依頼文を整える",
    menu: "edit",
    palette: true,
    enabled: (state) => !state.hub_project_open && state.enhance_enabled,
    run: (state, context) => context.mutate("enhance_prompt", {
      text: state.draft_prompt,
      expectedTarget: draftMutationTarget(state),
      expectedRunTarget: state.run_target,
    }),
  },
  {
    id: "review-uncommitted",
    label: "未コミット差分をレビュー",
    palette: true,
    enabled: (state) => !state.hub_project_open && composerCapabilities(state, state.draft_prompt).canReviewUncommitted,
    run: (state, context) => context.mutate("review_uncommitted", {
      text: state.draft_prompt,
      expectedTarget: draftMutationTarget(state),
      expectedRunTarget: state.run_target,
    }),
  },
  {
    id: "formal-verification",
    label: "形式検証モード",
    enabled: (state) => !state.hub_project_open && !state.navigation_loading && state.formal_verification != null
      && (!state.busy || state.draft_target.sessionId !== null),
    run: (state, context) => {
      context.uiState.pendingLocalConfirmation = {
        kind: "verification",
        expectedTarget: draftMutationTarget(state),
        revision: state.session_settings.target?.settingsRevision ?? null,
        locked: state.formal_verification === true,
        running: state.busy,
      };
      context.rerender();
    },
  },
  {
    id: "enable-verification",
    label: "ONにする",
    enabled: (_state, _payload, model) => {
      const c = model.local.modal.localConfirmation;
      return c?.kind === "verification" && !c.locked && !model.local.modal.localDecisionPending;
    },
    run: async (_state, context) => {
      const c = context.uiState.pendingLocalConfirmation;
      if (c?.kind !== "verification" || c.locked || !beginLocalDecision(context.uiState, true)) return;
      context.rerender();
      try {
        const next = await command<DesktopWebState>("set_formal_verification", {
          expectedTarget: c.expectedTarget, settingsRevision: c.revision, enabled: true,
        });
        finishLocalDecision(context.uiState);
        if (context.uiState.pendingLocalConfirmation === c) context.uiState.pendingLocalConfirmation = null;
        context.acceptProjection(next);
      } catch (error) {
        failLocalDecision(context.uiState, "形式検証モードを変更できませんでした。");
        if (!context.recoverCommandConflict(error)) context.reportError(error);
        context.rerender();
      }
    },
  },
  {
    id: "toggle-access",
    label: "承認方法を切り替える",
    shortcut: "F8",
    palette: true,
    enabled: (state, _payload, model) => !state.hub_project_open && state.config_draft.access_mode_mutation_enabled
      && !model.local.configMutationPending,
    run: (state, context) => context.mutate("toggle_access_mode", {
      expectedTarget: state.access_target,
      draftValues: context.prepareConfigSnapshot(state.config_target) ?? [],
    }),
  },
  {
    id: "discard-config-draft",
    label: "設定の変更を破棄",
    enabled: (state, _payload, model) => state.config_draft.discard_enabled
      && !model.local.configMutationPending,
    run: (_state, context) => resetConfigDraft(context),
  },
  {
    id: "toggle-session-archived-search",
    label: "アーカイブ済みを含める",
    shortcut: "Ctrl+I",
    palette: true,
    enabled: (state) => !state.hub_project_open && navigationIsIdle(state),
    run: (state, context) => context.mutate("set_session_search_include_archived", {
      includeArchived: !state.session_search_include_archived,
      expectedTarget: {
        workspacePath: state.workspace_path,
        projectId: state.project_rows[state.selected_project_index]?.project_id ?? null,
      },
    }),
  },
  {
    id: "export-transcript",
    label: "表示中の会話をMarkdownで保存",
    shortcut: "F9",
    palette: true,
    enabled: (state) => !state.hub_project_open && state.history_export_enabled && navigationIsIdle(state),
    run: (state, context, payload) => runSessionRowMutation("export_transcript_markdown", state, context, payload),
  },
  {
    id: "export-history",
    label: "選択したチャットをMarkdownで保存",
    palette: true,
    enabled: (state) => !state.hub_project_open && state.history_export_enabled && selectedSessionAvailable(state) && navigationIsIdle(state),
    run: (state, context, payload) => runSessionRowMutation("export_history_markdown", state, context, payload),
  },
  {
    id: "rejoin-session",
    label: "実行中のチャットを開く",
    palette: true,
    enabled: targetSessionActive,
    run: (state, context, payload) => runSessionRowMutation("rejoin_session", state, context, payload),
  },
  {
    id: "archive-session",
    label: "チャットを一覧から隠す",
    palette: true,
    enabled: targetSessionArchiveable,
    run: (state, context, payload) => requestLocalArchiveState("archive_session", targetSessionIndex(state, payload), state, context),
  },
  {
    id: "unarchive-session",
    label: "チャットを一覧に戻す",
    palette: true,
    enabled: targetSessionRestorable,
    run: (state, context, payload) => requestLocalArchiveState("unarchive_session", targetSessionIndex(state, payload), state, context),
  },
  {
    id: "rollback-session",
    label: "最後の実行前に戻す",
    palette: true,
    enabled: targetSessionInactive,
    run: (state, context, payload) => requestLocalRollback(targetSessionIndex(state, payload), state, context),
  },
  {
    id: "fork-session",
    label: "会話を引き継いで新しいチャットを作る",
    palette: true,
    enabled: targetSessionInactive,
    run: (state, context, payload) => runSessionRowMutation("fork_session", state, context, payload),
  },
  {
    id: "interrupt-session",
    label: "実行中のチャットを停止",
    palette: true,
    enabled: targetSessionInterruptable,
    run: (state, context, payload) => runSessionRowMutation("interrupt_session", state, context, payload),
  },
  {
    id: "delete-session",
    label: "チャットを削除",
    enabled: targetSessionInactive,
    run: (state, context, payload) => requestLocalDelete("session", targetSessionIndex(state, payload), state, context),
  },
  {
    id: "delete-chat-session",
    label: "チャットを削除",
    enabled: targetQuickChatDeleteAvailable,
    run: (state, context, payload) => requestLocalDelete("chat_session", payload.index, state, context),
  },
  {
    id: "project-memory",
    label: "プロジェクトのメモリ",
    enabled: (state, payload) => !state.hub_project_open && navigationIsIdle(state) && !!state.project_rows[payload.index],
    run: (state, _context, payload) => openMemory(state, payload.index),
  },
  {
    id: "toggle-next-prompt",
    label: "次の依頼の候補を切り替える",
    enabled: always,
    run: (state, context) => context.mutate("set_next_prompt_enabled", { enabled: !state.next_prompt_enabled }),
  },
  {
    id: "memory-settings",
    label: "メモリの設定",
    enabled: always,
    run: state => openMemory(state),
  },
  {
    id: "delete-project",
    label: "プロジェクトを削除",
    enabled: navigationIsIdle,
    run: (state, context, payload) => requestLocalDelete("project", payload.index, state, context),
  },
  {
    id: "load-previous-turn-page",
    label: "以前の履歴を読み込む",
    palette: true,
    enabled: (state) => !state.hub_project_open && state.turn_page_admission_open && !turnPageLoadPending(state) && state.turn_page_offset > 0,
    run: (state, context) => runTurnPageMutation("load_previous_turn_page", state, context),
  },
  {
    id: "load-next-turn-page",
    label: "新しい履歴へ移動",
    enabled: (state) => !state.hub_project_open && state.turn_page_admission_open && !turnPageLoadPending(state) && state.turn_page_has_more,
    run: (state, context) => runTurnPageMutation("load_next_turn_page", state, context),
  },
  {
    id: "toggle-artifact-pane",
    label: "成果物パネルの表示切替",
    palette: true,
    enabled: always,
    run: (_state, context) => {
      const collapsing = !context.uiState.artifactPaneCollapsed;
      if (collapsing && context.uiState.artifactPaneMode !== "output") {
        showOutputPane(context.uiState);
      }
      setArtifactPaneCollapsed(context.uiState, collapsing);
      context.uiState.artifactPaneFocusAfterRender = collapsing ? "trigger" : "content";
      context.rerender();
    },
  },
  {
    id: "show-side-chat-pane",
    label: "サイドチャットを表示",
    palette: true,
    enabled: (state, _payload, model) => !state.hub_project_open && sideChatOwnerSessionId(state) !== null
      && model.local.sideChat.operationsOpen
      && !model.local.sideChat.mutationPending,
    run: (state, context) => showSideChatPane(state, context),
  },
  {
    id: "capture-side-chat-direct-provider",
    label: "この会話に直接接続の設定を適用",
    enabled: (state, _payload, model) => Boolean(state.side_chat.direct_provider_capture?.enabled)
      && model.local.sideChat.operationsOpen && !model.local.sideChat.mutationPending,
    run: async (state, context) => {
      const side = state.side_chat;
      const ownerSessionId = sideChatOwnerSessionId(state);
      if (!ownerSessionId || !side.chat_id || !side.direct_provider_capture?.enabled
        || sideChatMutationPending(context.uiState, ownerSessionId)) return;
      context.uiState.sideChatMutations.set(ownerSessionId, { kind: "capture", chatId: side.chat_id, generation: side.generation });
      context.rerender();
      try {
        await context.mutate("capture_side_chat_direct_provider", {
          ownerSessionId, sideChatId: side.chat_id, expectedGeneration: side.generation,
          expectedDraftRevision: side.draft_revision, expectedConfigGeneration: state.config_target.configGeneration,
        });
      } finally {
        context.uiState.sideChatMutations.delete(ownerSessionId);
        context.rerender();
      }
    },
  },
  {
    id: "quote-selection-to-side-chat",
    label: "選択範囲をサイドチャットで引用",
    enabled: (state, _payload, model) => !state.side_chat.deleting
      && sideChatOwnerSessionId(state) !== null
      && model.local.sideChat.operationsOpen
      && !model.local.sideChat.mutationPending,
    run: (state, context, payload) => quoteSelectionToSideChat(
      state,
      context,
      payload.sideChatQuote,
      payload.sideChatQuoteOwnerSessionId,
    ),
  },
  {
    id: "load-side-chat-models",
    label: "サイドチャットのモデル一覧を読み込む",
    enabled: (_state, _payload, model) => model.local.sideChat.catalogLoadEnabled,
    run: (state, context) => loadSideChatModels(state, context),
  },
  {
    id: "send-side-chat",
    label: "サイドチャットへ送信",
    enabled: (state, _payload, model) => !state.side_chat.deleting
      && state.side_chat.can_send
      && sideChatCommandTarget(state) !== null
      && model.local.sideChat.operationsOpen
      && !model.local.sideChat.mutationPending
      && model.local.sideChat.deleteConfirmation === null
      && model.local.sideChat.draft.trim().length > 0,
    run: (state, context) => submitSideChat(state, context),
  },
  {
    id: "cancel-side-chat",
    label: "サイドチャットを停止",
    enabled: (state, _payload, model) => !state.side_chat.deleting
      && state.side_chat.can_cancel
      && sideChatCommandTarget(state) !== null
      && model.local.sideChat.operationsOpen
      && !model.local.sideChat.mutationPending
      && model.local.sideChat.deleteConfirmation === null,
    run: (state, context) => cancelSideChat(state, context),
  },
  {
    id: "request-delete-side-chat",
    label: "サイドチャットを削除",
    enabled: (state, _payload, model) => !state.side_chat.deleting
      && sideChatCommandTarget(state) !== null
      && model.local.sideChat.operationsOpen
      && !model.local.sideChat.mutationPending,
    run: (state, context) => requestDeleteSideChat(state, context),
  },
  {
    id: "cancel-delete-side-chat",
    label: "サイドチャットの削除をキャンセル",
    enabled: (state, _payload, model) => !state.side_chat.deleting
      && sideChatCommandTarget(state) !== null
      && model.local.sideChat.operationsOpen
      && !model.local.sideChat.mutationPending
      && sideChatDeleteConfirmationStillTargets(model.local.sideChat.deleteConfirmation, state),
    run: (state, context) => cancelDeleteSideChat(state, context),
  },
  {
    id: "confirm-delete-side-chat",
    label: "サイドチャットを削除する",
    enabled: (state, _payload, model) => !state.side_chat.deleting
      && sideChatCommandTarget(state) !== null
      && model.local.sideChat.operationsOpen
      && !model.local.sideChat.mutationPending
      && sideChatDeleteConfirmationStillTargets(model.local.sideChat.deleteConfirmation, state),
    run: (state, context) => confirmDeleteSideChat(state, context),
  },
  {
    id: "show-agent-pane",
    label: "サブエージェント履歴を表示",
    enabled: (state) => state.agent_activity_rows.length > 0,
    run: async (state, context, payload) => {
      if (!openAgentPane(context.uiState, state, payload.value)) return;
      context.rerender();
      const selectedAgentPath = context.uiState.selectedAgentPath;
      if (selectedAgentPath) await context.loadAgentExecution(state, selectedAgentPath);
    },
  },
  {
    id: "show-agent-list",
    label: "サブエージェント一覧に戻る",
    enabled: always,
    run: (_state, context) => {
      showAgentList(context.uiState);
      context.rerender();
    },
  },
  {
    id: "interrupt-agent",
    label: "サブエージェントを停止",
    enabled: (state, payload) => state.agent_activity_rows.some(
      (row) => row.agent_path === payload.value
        && snapshotAgentInterruptTarget(row.interrupt_target) !== null,
    ),
    run: async (state, context, payload) => {
      const row = state.agent_activity_rows.find((candidate) => candidate.agent_path === payload.value);
      const expectedTarget = snapshotAgentInterruptTarget(row?.interrupt_target);
      if (!expectedTarget) return;
      await context.mutate("interrupt_agent", {
        expectedTarget,
      });
    },
  },
  {
    id: "show-output-pane",
    label: "出力パネルに戻る",
    enabled: always,
    run: (_state, context) => {
      showOutputPane(context.uiState, true);
      context.rerender();
    },
  },
  {
    id: "close-pane-tab",
    label: "右側のタブを閉じる",
    enabled: (_state, payload) => payload.value === "side_chat" || payload.value === "agents",
    run: (_state, context, payload) => {
      if (payload.value !== "side_chat" && payload.value !== "agents") return;
      if (closePaneTab(context.uiState, payload.value)) context.rerender();
    },
  },
  {
    id: "open-file-view",
    label: "ファイルを右側で開く",
    enabled: (state, payload) => fileViewAvailable(state, payload.value),
    run: (state, context, payload) => context.openFileView(state, payload.value, "content"),
  },
  {
    id: "open-file-changes",
    label: "ファイルの変更を右側で開く",
    enabled: (state, payload) => fileViewAvailable(state, payload.value),
    run: (state, context, payload) => context.openFileView(state, payload.value, "changes"),
  },
  {
    id: "reload-file-view",
    label: "ファイルを読み込み直す",
    enabled: (state, payload) => fileViewAvailable(state, payload.value),
    run: (state, context, payload) => context.openFileView(state, payload.value, null),
  },
  {
    id: "select-file-tab",
    label: "ファイルのタブを表示",
    enabled: always,
    run: (_state, context, payload) => {
      if (!selectFileViewTab(context.uiState.fileView, payload.value)) return;
      context.uiState.artifactPaneMode = "file";
      context.rerender();
    },
  },
  {
    id: "close-file-tab",
    label: "ファイルのタブを閉じる",
    enabled: always,
    run: (_state, context, payload) => {
      const next = closeFileViewTab(context.uiState.fileView, payload.value);
      if (next === null && context.uiState.artifactPaneMode === "file") showOutputPane(context.uiState);
      context.rerender();
    },
  },
  {
    id: "show-file-content",
    label: "ファイルの内容を表示",
    enabled: always,
    run: (_state, context, payload) => {
      if (setFileViewMode(context.uiState.fileView, payload.value, "content")) context.rerender();
    },
  },
  {
    id: "show-file-changes",
    label: "ファイルの変更を表示",
    enabled: always,
    run: (_state, context, payload) => {
      if (setFileViewMode(context.uiState.fileView, payload.value, "changes")) context.rerender();
    },
  },
  {
    id: "jump-history-anchor",
    label: "会話履歴へ移動",
    enabled: always,
    run: (_state, context, payload) => context.jumpToHistoryAnchor(payload.value),
  },
  {
    id: "load-previous-agent-execution-page",
    label: "以前の実行履歴",
    enabled: always,
    run: async (state, context, payload) => {
      await context.loadPreviousAgentExecutionPage(state, payload.value);
    },
  },
  {
    id: "open-artifact-folder",
    label: "成果物のフォルダーを開く",
    palette: true,
    enabled: (state) => selectedArtifactAvailable(state) && navigationIsIdle(state),
    run: (state, context) => {
      const index = state.selected_artifact_index;
      const args = rowMutationArgs(state, index, state.artifact_rows[index]?.path);
      return args ? context.mutate("open_artifact_folder", args) : undefined;
    },
  },
  {
    id: "load-provider-models",
    label: "AIのモデル一覧を読み込む",
    palette: true,
    enabled: (state, _payload, model) => (
      state.overlay === "initial_setup"
        ? validateInitialSetupStep(
            "provider",
            state.config_fields,
            currentConfigValues(state),
          ).ok && !state.provider_loading
        : providerCapabilities(state).canLoadProviderModels
    ) && !model.local.configMutationPending,
    run: (state, context) => {
      if (state.overlay === "initial_setup" || state.overlay === "config") {
        synchronizeInitialSetupProviderDraft(state, context.uiState);
      }
      const request = beginProviderCatalogRequest(context.uiState, state);
      if (!request) return;
      context.rerender();
      return context.mutate(
        "load_provider_models",
        providerDraftPayload(
          context.uiState.drafts.provider,
          state.config_target,
        ),
      );
    },
  },
  {
    id: "check-docling-readiness",
    label: "Doclingの接続を確認",
    enabled: (state, _payload, model) => doclingReadinessCheckEnabled(state, model),
    run: async (state, context) => {
      if (state.overlay === "initial_setup") {
        await checkInitialSetupDoclingReadiness(state, context);
        return;
      }
      const request = beginDoclingReadinessRequest(context.uiState, state.config_target);
      if (!request) return;
      context.rerender();
      try {
        await context.mutate("check_docling_readiness", {
          expectedTarget: { ...request.expectedTarget },
        });
      } finally {
        if (finishDoclingReadinessRequest(context.uiState, request)) context.rerender();
      }
    },
  },
  {
    id: "apply-provider-session",
    label: "接続設定を設定ファイルに保存せず適用",
    palette: true,
    enabled: (state, _payload, model) => state.provider_apply_enabled
      && !model.local.configMutationPending,
    run: (state, context) => {
      const draftValues = context.prepareConfigSnapshot(state.config_target);
      if (!draftValues) return;
      return context.mutate(
        "apply_provider_session",
        providerDraftPayload(context.uiState.drafts.provider, state.config_target, draftValues),
      );
    },
  },
  {
    id: "save-provider-global",
    label: "接続設定をファイルに保存",
    palette: true,
    enabled: (state, _payload, model) => state.provider_apply_enabled
      && !model.local.configMutationPending,
    run: (state, context) => {
      const draftValues = context.prepareConfigSnapshot(state.config_target);
      if (!draftValues) return;
      return context.mutate(
        "save_provider_global",
        providerDraftPayload(context.uiState.drafts.provider, state.config_target, draftValues),
      );
    },
  },
  {
    id: "apply-session-config",
    label: "入力中の設定を設定ファイルに保存せず適用",
    palette: true,
    enabled: (state, _payload, model) => state.config_draft.commit_enabled
      && !model.local.configMutationPending,
    run: (_state, context) => runConfigMutation("apply_session_config", context),
  },
  {
    id: "save-global-config",
    label: "編集中の設定を設定ファイルに保存",
    palette: true,
    enabled: (state, _payload, model) => state.config_draft.commit_enabled
      && !model.local.configMutationPending,
    run: (_state, context) => runConfigMutation("save_global_config", context),
  },
  {
    id: "select-provider-model",
    label: "AIモデルを選ぶ",
    enabled: (state, payload) => state.provider_model_ids[payload.index] !== undefined,
    run: (state, context, payload) => {
      const modelId = state.provider_model_ids[payload.index];
      if (!modelId) return;
      context.uiState.drafts.provider.selectedModelId = modelId;
      context.uiState.drafts.providerRevision += 1;
      context.rerender();
    },
  },
  {
    id: "switch-workspace",
    label: "作業フォルダーを切り替える",
    palette: true,
    enabled: navigationIsIdle,
    run: (state, context) => context.mutate("switch_workspace", {
      text: state.workspace_input,
      expectedTarget: draftMutationTarget(state),
    }),
  },
  {
    id: "browse-workspace",
    label: "作業フォルダーを選ぶ",
    palette: true,
    enabled: always,
    run: (state, context) => context.mutate("browse_workspace", {
      text: state.workspace_input,
      expectedTarget: draftMutationTarget(state),
    }),
  },
  { id: "open-typed-path", label: "入力パスを開く", palette: true, enabled: always, run: (state, context) => context.mutate("open_typed_path", { text: state.workspace_input, expectedTarget: draftMutationTarget(state) }) },
  { id: "open-global-config-folder", label: "設定フォルダーを開く", palette: true, enabled: always, run: (_state, context) => runWithoutRender("open_global_config_folder", context) },
  { id: "open-user-data-folder", label: "データフォルダーを開く", palette: true, enabled: always, run: (_state, context) => runWithoutRender("open_user_data_folder", context) },
  { id: "set-image", label: "画像を添付", palette: true, enabled: (state) => !state.hub_project_open && state.image_input_enabled, run: (state, context) => context.mutate("attach_image", { text: state.image_input, expectedTarget: draftMutationTarget(state) }) },
  { id: "browse-image", label: "画像を参照", palette: true, enabled: (state) => !state.hub_project_open && state.image_input_enabled, run: (state, context) => context.mutate("browse_image", { expectedTarget: draftMutationTarget(state) }) },
  { id: "clear-images", label: "添付を解除", palette: true, enabled: (state) => !state.hub_project_open && state.attached_images.length > 0, run: (state, context) => context.mutate("clear_images", { expectedTarget: draftMutationTarget(state) }) },
  { id: "approve-deferred", label: "一度だけ許可して続ける",
    enabled: (state, payload) => !state.confirmation_visible && state.access_label === "auto_review"
      && Boolean(state.deferred_permissions?.some(item => item.id === payload.value && item.reviewable)),
    run: (state, context, payload) => context.mutate("approve_deferred", {
      sessionId: state.draft_target.sessionId, permissionId: payload.value, expectedRunTarget: state.run_target,
    }) },
  { id: "comment-permission", label: "実行せずに返信する", enabled: (state, _payload, model) => state.confirmation_visible && !state.confirmation?.remote && model.local.modal.permissionDecision?.phase !== "submitting", run: (_state, context) => context.submitPermissionDecision("denied", true) },
  {
    id: "approve-permission", label: "確認した操作を実行",
    enabled: (state, _payload, model) => state.confirmation_visible
      && model.local.modal.permissionDecision?.phase !== "submitting"
      && !model.local.modal.permissionInput?.comment.trim(),
    run: (_state, context) => context.submitPermissionDecision("approved"),
  },
  { id: "deny-permission", label: "確認した操作を許可しない", enabled: (state, _payload, model) => state.confirmation_visible && Boolean(state.confirmation?.remote) && model.local.modal.permissionDecision?.phase !== "submitting", run: (_state, context) => context.submitPermissionDecision("denied") },
  { id: "abort-permission", label: "操作を実行せず指示を変更", enabled: (state, _payload, model) => state.confirmation_visible && model.local.modal.permissionDecision?.phase !== "submitting", run: (_state, context) => context.submitPermissionDecision("abort") },
  {
    id: "toggle-token-meter",
    label: "トークンの内訳を開閉",
    enabled: () => true,
    run: (_state, context) => {
      context.uiState.tokenMeterOpen = !context.uiState.tokenMeterOpen;
      context.rerender();
      if (typeof document !== "undefined") {
        document.querySelector<HTMLButtonElement>(".token-meter")?.focus({ preventScroll: true });
      }
    },
  },
  {
    id: "toggle-attachment-tray",
    label: "添付トレイ切替",
    enabled: (state) => state.image_input_enabled,
    run: (_state, context) => {
      context.uiState.attachmentTrayOpen = !context.uiState.attachmentTrayOpen;
      context.rerender();
    },
  },
  {
    id: "dismiss-ui-error",
    label: "エラーを閉じる",
    enabled: (_state, _payload, model) => model.local.recoverableError !== null,
    run: (_state, context) => {
      if (typeof document !== "undefined") {
        const active = document.activeElement;
        if (
          active instanceof HTMLElement
          && active.closest("[data-settings-preserve-focused-region]") !== null
        ) active.blur();
      }
      context.uiState.recoverableError = null;
      context.uiState.recoverableErrorOwner = null;
      context.rerender();
    },
  },
  {
    id: "new-project-session",
    label: "プロジェクトに新しいチャットを作成",
    enabled: (state, payload) => navigationIsIdle(state)
      && indexedRowMutationAvailable(state, payload.index, state.project_rows[payload.index]?.project_id),
    run: (state, context, payload) => runIndexedMutation(
      "new_project_session",
      payload.index,
      state.project_rows[payload.index]?.project_id,
      state,
      context,
    ),
  },
  {
    id: "project",
    label: "プロジェクトを選択",
    enabled: (state, payload) => navigationIsIdle(state)
      && indexedRowMutationAvailable(state, payload.index, state.project_rows[payload.index]?.project_id),
    run: (state, context, payload) => runIndexedMutation(
      "select_project",
      payload.index,
      state.project_rows[payload.index]?.project_id,
      state,
      context,
    ),
  },
  {
    id: "session",
    label: "チャットを選択",
    enabled: (state, payload) => navigationIsIdle(state)
      && indexedRowMutationAvailable(state, payload.index, state.session_rows[payload.index]?.session_id),
    run: (state, context, payload) => runIndexedMutation(
      "select_session",
      payload.index,
      state.session_rows[payload.index]?.session_id,
      state,
      context,
    ),
  },
  {
    id: "chat-session",
    label: "チャットを選択",
    enabled: (state, payload) => navigationIsIdle(state)
      && indexedRowMutationAvailable(state, payload.index, state.chat_session_rows[payload.index]?.session_id),
    run: (state, context, payload) => runIndexedMutation(
      "select_chat_session",
      payload.index,
      state.chat_session_rows[payload.index]?.session_id,
      state,
      context,
    ),
  },
  {
    id: "cancel-local-confirm",
    label: "確認をキャンセル",
    enabled: (_state, _payload, model) => model.local.modal.localConfirmation !== null
      && !model.local.modal.localDecisionPending,
    run: (state, context) => {
      if (context.uiState.localConfirmationDecisionPending) return;
      const pending = context.uiState.pendingLocalConfirmation;
      if (
        pending?.kind === "settings_close"
        && settingsCloseTargetStillMatches(pending.expectedTarget, state)
      ) {
        context.uiState.settingsActionFocusContinuation = {
          target: { ...pending.expectedTarget },
          primaryAction: "close-overlay",
          fallbackAction: null,
        };
      }
      context.uiState.pendingLocalConfirmation = null;
      finishLocalDecision(context.uiState);
      context.rerender();
    },
  },
  {
    id: "confirm-local-delete",
    label: "削除を確認",
    enabled: (_state, _payload, model) => Boolean(
      model.local.modal.localConfirmation
      && !model.local.modal.localDecisionPending
      && (model.local.modal.localConfirmation.kind === "project"
        || model.local.modal.localConfirmation.kind === "session"
        || model.local.modal.localConfirmation.kind === "chat_session"),
    ),
    run: (_state, context) => confirmLocalDelete(context),
  },
  {
    id: "confirm-local-archive-state",
    label: "アーカイブ状態の変更を確認",
    enabled: (_state, _payload, model) => Boolean(
      model.local.modal.localConfirmation
      && !model.local.modal.localDecisionPending
      && (model.local.modal.localConfirmation.kind === "archive_session"
        || model.local.modal.localConfirmation.kind === "unarchive_session"),
    ),
    run: (_state, context) => confirmLocalArchiveState(context),
  },
  {
    id: "confirm-local-rollback",
    label: "最後の実行の取り消しを確認",
    enabled: (_state, _payload, model) => model.local.modal.localConfirmation?.kind === "rollback_session"
      && !model.local.modal.localDecisionPending,
    run: (_state, context) => confirmLocalRollback(context),
  },
  {
    id: "confirm-settings-discard-close",
    label: "未保存の設定を破棄して閉じる",
    enabled: (state, _payload, model) => {
      const confirmation = model.local.modal.localConfirmation;
      return confirmation?.kind === "settings_close"
        && !model.local.modal.localDecisionPending
        && state.config_draft.dirty
        && settingsCloseTargetStillMatches(confirmation.expectedTarget, state);
    },
    run: (_state, context) => confirmSettingsDiscardClose(context),
  },
  {
    id: "confirm-session-settings-discard-close",
    label: "チャットの設定の変更を破棄して閉じる",
    enabled: (state, _payload, model) => {
      const confirmation = model.local.modal.localConfirmation;
      const target = state.session_settings?.target ?? null;
      return confirmation?.kind === "session_settings_close"
        && !model.local.modal.localDecisionPending
        && model.local.sessionSettings.dirty
        && (
          target === null
          || sameSessionSettingsRootOwner(confirmation.expectedTarget, target)
        );
    },
    run: (_state, context) => confirmSessionSettingsDiscardClose(context),
  },
  {
    id: "artifact",
    label: "成果物を選択",
    enabled: (state, payload) => indexedRowMutationAvailable(
      state,
      payload.index,
      state.artifact_rows[payload.index]?.path,
    ),
    run: async (state, context, payload) => {
      const path = state.artifact_rows[payload.index]?.path;
      await runIndexedMutation("select_artifact", payload.index, path, state, context);
      const projection = context.getProjection();
      if (path && projection) await context.openFileView(projection, path, "content");
    },
  },
  {
    id: "remove-image",
    label: "添付画像を削除",
    enabled: (state, payload) => indexedRowMutationAvailable(
      state,
      payload.index,
      state.attached_images[payload.index],
    ),
    run: (state, context, payload) => runIndexedMutation(
      "remove_image",
      payload.index,
      state.attached_images[payload.index],
      state,
      context,
    ),
  },
  {
    id: "send-review-enhanced",
    label: "改善した依頼文を送信",
    enabled: (state) => !state.hub_project_open && state.send_enhanced_enabled
      && snapshotPromptReviewMutationTarget(state.review_target) !== null,
    run: async (state, context) => {
      const expectedTarget = snapshotPromptReviewMutationTarget(state.review_target);
      if (!state.send_enhanced_enabled || !expectedTarget) return;
      await context.mutate("send_prompt_review", {
        enhanced: true,
        text: state.review_draft_text,
        expectedTarget,
        expectedRunTarget: state.run_target,
      });
    },
  },
  {
    id: "send-review-raw",
    label: "元の依頼文を送信",
    enabled: (state) => !state.hub_project_open && state.send_raw_enabled
      && snapshotPromptReviewMutationTarget(state.review_target) !== null,
    run: async (state, context) => {
      const expectedTarget = snapshotPromptReviewMutationTarget(state.review_target);
      if (!state.send_raw_enabled || !expectedTarget) return;
      await context.mutate("send_prompt_review", {
        enhanced: false,
        text: state.review_draft_text,
        expectedTarget,
        expectedRunTarget: state.run_target,
      });
    },
  },
  {
    id: "cancel-review",
    label: "依頼文の推敲をキャンセル",
    enabled: (state) => snapshotPromptReviewMutationTarget(state.review_target) !== null,
    run: async (state, context) => {
      const expectedTarget = snapshotPromptReviewMutationTarget(state.review_target);
      if (!expectedTarget) return;
      await context.mutate("cancel_prompt_review", { expectedTarget });
    },
  },
  { id: "show-file-menu", label: "ファイルメニューを表示", enabled: always, run: (_state, context) => context.mutate("show_file_menu") },
  { id: "show-edit-menu", label: "編集メニューを表示", enabled: always, run: (_state, context) => context.mutate("show_edit_menu") },
  { id: "show-view-menu", label: "表示メニューを表示", enabled: always, run: (_state, context) => context.mutate("show_view_menu") },
  { id: "show-help-menu", label: "ヘルプメニューを表示", enabled: always, run: (_state, context) => context.mutate("show_help_menu") },
  {
    id: "close-overlay",
    label: "画面を閉じる",
    enabled: (state, _payload, model) => !startupSetupRequired(state)
      && (state.overlay !== "hub" || (!model.local.hub.pending && !model.local.deviceNetwork.pending))
      && (state.overlay !== "config" || !model.local.configMutationPending)
      && (state.overlay !== "session_settings" || !model.local.sessionSettings.mutationPending)
      && (state.overlay !== "prompt_review"
        || snapshotPromptReviewMutationTarget(state.review_target) !== null),
    run: async (state, context) => {
      if (startupSetupRequired(state)) return;
      if (state.overlay === "prompt_review") {
        const expectedTarget = snapshotPromptReviewMutationTarget(state.review_target);
        if (!expectedTarget) return;
        await context.mutate("cancel_prompt_review", { expectedTarget });
        return;
      }
      if (state.overlay === "config") {
        await requestSettingsClose(state, context);
        return;
      }
      if (state.overlay === "session_settings") {
        await requestSessionSettingsClose(state, context);
        return;
      }
      await context.mutate("close_overlay");
    },
  },
  {
    id: "import-config-toml",
    label: "TOML設定をインポート",
    enabled: (state, _payload, model) => state.overlay === "initial_setup"
      ? startupSetupRequired(state)
        && state.startup.setup_target !== null
        && model.local.initialSetup.step === "start"
        && model.local.initialSetup.auxiliaryPendingKind === null
        && !model.local.initialSetup.finishPending
        && !model.local.configMutationPending
      : state.config_draft.external_owner_mutation_open
        && !model.local.configMutationPending,
    run: (state, context) => state.overlay === "initial_setup"
      ? loadInitialSetupConfigToml(state, context)
      : importConfigToml(state, context),
  },
  {
    id: "initial-setup-hub",
    label: "Hubの共通設定で始める",
    enabled: (state, _payload, model) => startupSetupRequired(state) && state.overlay === "initial_setup"
      && state.startup.setup_target !== null && model.local.initialSetup.step === "start"
      && !model.local.initialSetup.finishPending && model.local.initialSetup.auxiliaryPendingKind === null
      && !model.local.configMutationPending,
    run: startInitialSetupWithHub,
  },
  {
    id: "insert-command",
    label: "コマンドを挿入",
    enabled: (state, payload) => !state.hub_project_open && state.command_rows[payload.index] !== undefined,
    run: (state, context, payload) => context.insertCommandFromPalette(state, payload.index),
  },
  { id: "minimize-window", label: "最小化", enabled: always, run: () => command("minimize_window") },
  {
    id: "toggle-maximize-window",
    label: "最大化／元のサイズに戻す",
    enabled: always,
    run: async (_state, context) => context.setWindowMaximized(await command<boolean>("toggle_maximize_window")),
  },
  { id: "close-window", label: "ウィンドウを閉じる（トレイに格納）", enabled: always, run: (_state, context) => command("hide_to_tray").catch(() => context.desktopWindow.hide()) },
  {
    id: "prepare-update",
    label: "更新の準備（仕事の完了を待って終了）",
    menu: "file",
    palette: true,
    enabled: (state) => !state.exit_requested && !state.update_preparation,
    run: () => command("prepare_update"),
  },
  {
    id: "cancel-update-preparation",
    label: "更新の準備を取りやめる",
    palette: true,
    enabled: (state) => !state.exit_requested && Boolean(state.update_preparation),
    run: () => command("cancel_update_preparation"),
  },
  { id: "exit-app", label: "moyAIを終了（このPCの仕事も停止）", menu: "file", palette: true, enabled: always, run: () => command("exit_app") },
] satisfies readonly ActionSourceDefinition[];

export type ActionId = typeof ACTION_DEFINITIONS[number]["id"];

/** The sole normalized GUI action registry. Every surface and dispatcher consumes this shape. */
export const ACTIONS: readonly ActionDefinition[] = Object.freeze(
  ACTION_DEFINITIONS.map((definition) => ({
    ...definition,
    enabled: (model: DesktopRenderModel, payload: ActionPayload) =>
      definition.enabled?.(model.view as DesktopViewState, payload, model) ?? true,
  })),
);

export const ACTION_IDS: readonly ActionId[] = Object.freeze(
  ACTION_DEFINITIONS.map((action) => action.id),
);

export const ACTION_BY_ID = new Map<ActionId, ActionDefinition>();
for (const action of ACTIONS) {
  if (ACTION_BY_ID.has(action.id)) {
    throw new Error(`Duplicate GUI action: ${action.id}`);
  }
  ACTION_BY_ID.set(action.id as ActionId, action);
}

export function actionById(id: string): ActionDefinition | undefined {
  return ACTION_BY_ID.get(id as ActionId);
}

const NO_ACTION_PAYLOAD: ActionPayload = { index: -1, value: "" };

export function actionEnabled(
  action: ActionDefinition,
  model: DesktopRenderModel,
  payload: ActionPayload = NO_ACTION_PAYLOAD,
): boolean {
  return action.enabled(model, payload);
}

export function actionEnabledById(
  id: string,
  model: DesktopRenderModel,
  payload: ActionPayload = NO_ACTION_PAYLOAD,
): boolean {
  const action = actionById(id);
  return action ? actionEnabled(action, model, payload) : false;
}

export function menuActions(menu: ActionMenu, model: DesktopRenderModel): ActionDefinition[] {
  return ACTIONS.filter((action) => action.menu === menu && actionEnabled(action, model));
}

export function shortcutActions(): ActionDefinition[] {
  return ACTIONS.filter((action) => action.shortcut);
}

export function paletteActions(
  model: DesktopRenderModel,
): ActionDefinition[] {
  const state = model.view;
  const query = state.local_search_text.trim().toLowerCase();
  return ACTIONS.filter((action) => action.palette)
    .filter((action) => {
      if (!query) return true;
      return action.label.toLowerCase().includes(query) || action.id.toLowerCase().includes(query);
    })
    .filter((action) => actionEnabled(action, model));
}

export async function dispatchAction(
  id: string,
  context: ActionContext,
  payload: ActionPayload,
): Promise<boolean> {
  const action = actionById(id);
  if (!action) return false;
  const model = context.getRenderModel();
  if (!model || !actionEnabled(action, model, payload)) return true;
  await action.run(model.view as DesktopViewState, context, payload);
  return true;
}

function indexedRowMutationAvailable(
  state: DesktopWebState,
  index: number,
  rowId: string | null | undefined,
): boolean {
  return rowMutationArgs(state, index, rowId) !== null;
}

async function runIndexedMutation(
  name: string,
  index: number,
  rowId: string | null | undefined,
  state: DesktopWebState,
  context: ActionContext,
): Promise<void> {
  const args = rowMutationArgs(state, index, rowId);
  if (args) await context.mutate(name, args);
}

function startupSetupRequired(state: DesktopWebState): boolean {
  return state.startup.initial_setup_required && state.startup.action_overlay === state.overlay;
}

export function beginConfigImportMutation(
  uiState: UiLocalState,
  target: ConfigMutationTarget,
  rerender: () => void,
) {
  uiState.externalConfigMutationPending = true;
  const request = beginConfigMutation(uiState, target);
  rerender();
  return request;
}

async function importConfigToml(state: DesktopViewState, context: ActionContext): Promise<void> {
  if (!state.config_draft.external_owner_mutation_open) return;
  try {
    const request = beginConfigImportMutation(
      context.uiState,
      state.config_target,
      context.rerender,
    );
    let nextState: DesktopWebState;
    let imported: boolean;
    try {
      [nextState, imported] = await command<[DesktopWebState, boolean]>("import_global_config_toml", {
        draftValues: context.prepareConfigSnapshot(state.config_target) ?? [],
        expectedTarget: request.target,
      });
    } catch (error) {
      const finished = finishConfigMutation(
        context.uiState,
        request,
        false,
        request.target,
        context.getViewState()?.config_target ?? null,
      );
      if (context.recoverCommandConflict(error)) return;
      if (!finished) return;
      context.rerender();
      context.reportError(error);
      return;
    }
    if (!finishConfigMutation(
      context.uiState,
      request,
      imported,
      nextState.config_target,
      context.getViewState()?.config_target ?? null,
    )) return;
    context.acceptProjection(nextState);
  } finally {
    context.uiState.externalConfigMutationPending = false;
    context.rerender();
  }
}

async function confirmLocalDelete(context: ActionContext): Promise<void> {
  const pending = context.uiState.pendingLocalConfirmation;
  if (!pending || context.uiState.localConfirmationDecisionPending) return;
  if (pending.kind === "project") {
    await runLocalConfirmationMutation(context, "delete_project", pending.index, pending.expectedTarget);
  } else if (pending.kind === "chat_session") {
    const projection = context.getProjection();
    const continuation = projection
      ? beginQuickChatDeleteFocusContinuation(projection, pending.index, pending.expectedTarget)
      : null;
    context.uiState.quickChatDeleteFocusContinuation = continuation;
    await runLocalConfirmationMutation(
      context,
      "delete_chat_session",
      pending.index,
      pending.expectedTarget,
      () => {
        context.uiState.quickChatDeleteFocusContinuation = null;
      },
    );
  } else if (pending.kind === "session") {
    await runLocalConfirmationMutation(context, "delete_session", pending.index, pending.expectedTarget);
  }
}

async function confirmLocalArchiveState(context: ActionContext): Promise<void> {
  const pending = context.uiState.pendingLocalConfirmation;
  if (
    !pending
    || context.uiState.localConfirmationDecisionPending
    || (pending.kind !== "archive_session" && pending.kind !== "unarchive_session")
  ) return;
  await runLocalConfirmationMutation(
    context,
    pending.kind === "archive_session" ? "archive_session" : "unarchive_session",
    pending.index,
    pending.expectedTarget,
  );
}

async function confirmLocalRollback(context: ActionContext): Promise<void> {
  const pending = context.uiState.pendingLocalConfirmation;
  if (!pending || context.uiState.localConfirmationDecisionPending || pending.kind !== "rollback_session") return;
  await runLocalConfirmationMutation(context, "rollback_session", pending.index, pending.expectedTarget);
}

async function runLocalConfirmationMutation(
  context: ActionContext,
  name: string,
  index: number,
  expectedTarget: RowMutationTarget,
  onFailure: () => void = () => undefined,
): Promise<void> {
  if (!beginLocalDecision(context.uiState, context.uiState.pendingLocalConfirmation !== null)) {
    onFailure();
    return;
  }
  context.rerender();
  try {
    const nextState = await command<DesktopWebState>(name, { index, expectedTarget });
    finishLocalDecision(context.uiState);
    context.uiState.pendingLocalConfirmation = null;
    context.acceptProjection(nextState);
  } catch (error) {
    onFailure();
    failLocalDecision(context.uiState, "処理を開始できませんでした。もう一度お試しください。");
    if (context.recoverCommandConflict(error)) {
      context.rerender();
      return;
    }
    context.rerender();
    context.reportError(error);
  }
}

function requestLocalArchiveState(
  kind: "archive_session" | "unarchive_session",
  index: number,
  state: DesktopWebState,
  context: ActionContext,
): void {
  if (!navigationIsIdle(state)) return;
  const row = state.session_rows[index];
  if (!row) return;
  const target = rowMutationArgs(state, index, row.session_id);
  if (!target) return;
  finishLocalDecision(context.uiState);
  context.uiState.pendingLocalConfirmation = {
    kind,
    index,
    title: row.label,
    detail: row.session_id,
    expectedTarget: target.expectedTarget,
  };
  context.rerender();
}

function requestLocalDelete(
  kind: "project" | "session" | "chat_session",
  index: number,
  state: DesktopWebState,
  context: ActionContext,
): void {
  if (!navigationIsIdle(state)) return;
  const row =
    kind === "project" ? state.project_rows[index] : kind === "chat_session" ? state.chat_session_rows[index] : state.session_rows[index];
  if (!row) return;
  const rowId = kind === "project" ? (row as ProjectRow).project_id : (row as SessionRow).session_id;
  const target = rowMutationArgs(state, index, rowId);
  if (!target) return;
  finishLocalDecision(context.uiState);
  context.uiState.pendingLocalConfirmation = {
    kind,
    index,
    title: row.label,
    detail: kind === "project" ? (row as ProjectRow).path : (row as SessionRow).session_id,
    expectedTarget: target.expectedTarget,
  };
  context.rerender();
}

function requestLocalRollback(index: number, state: DesktopWebState, context: ActionContext): void {
  if (!navigationIsIdle(state)) return;
  const row = state.session_rows[index];
  if (!row || row.loaded_status === "active") return;
  const target = rowMutationArgs(state, index, row.session_id);
  if (!target) return;
  finishLocalDecision(context.uiState);
  context.uiState.pendingLocalConfirmation = {
    kind: "rollback_session",
    index,
    title: row.label,
    detail: row.session_id,
    expectedTarget: target.expectedTarget,
  };
  context.rerender();
}
