import type {
  ConfigMutationTarget,
  DesktopWebState,
  RowMutationTarget,
  SessionSettingsMutationTarget,
} from "./types.ts";
import type { PermissionDecisionState } from "./decision_state.ts";
import { renderPermissionAgentIdentity } from "./render_agent_activity.ts";
import { runCanBeCancelled } from "./run_control.ts";
import { guardianReasonPrefix, permissionDetailLabel, permissionReviewReason, permissionRiskLabel } from "./permission_copy.ts";
import { escapeHtml } from "./utils.ts";

type RowLocalConfirmation = {
  kind: "project" | "session" | "chat_session" | "archive_session" | "unarchive_session" | "rollback_session";
  index: number;
  title: string;
  detail: string;
  expectedTarget: RowMutationTarget;
};

export type SettingsCloseConfirmation = {
  kind: "settings_close";
  expectedTarget: ConfigMutationTarget;
};

export type SessionSettingsCloseConfirmation = {
  kind: "session_settings_close";
  expectedTarget: SessionSettingsMutationTarget;
};

export type LocalConfirmation = RowLocalConfirmation
  | SettingsCloseConfirmation
  | SessionSettingsCloseConfirmation
  | { kind: "verification"; expectedTarget: DesktopWebState["draft_target"]; revision: string | null; locked: boolean; running: boolean };

export function renderConfirmation(
  state: DesktopWebState,
  decisionState: PermissionDecisionState | null = null,
): string {
  const confirmation = state.confirmation ?? {
    summary: state.confirmation_text || "権限確認が必要です",
    details: [],
    targets: [],
    outside_workspace: false,
    risks: [],
  };
  const targets = confirmation.targets.length > 0 ? confirmation.targets.join(", ") : "(なし)";
  const risks = confirmation.risks.length > 0 ? confirmation.risks.map(permissionRiskLabel).join("、") : "追加の検出事項なし";
  const reviewReason = permissionReviewReason(confirmation.details);
  const operationDetails = confirmation.details.filter(detail => !detail.startsWith(guardianReasonPrefix));
  const details = operationDetails.length > 0 ? [...operationDetails.filter(detail => detail.startsWith("Workdir: ")),
    ...operationDetails.filter(detail => !detail.startsWith("Workdir: "))].map(permissionDetailLabel).join("\n\n") : "なし";
  const agentPath = state.confirmation?.agent_path?.trim() ?? "";
  const agentTaskName = state.confirmation?.agent_task_name?.trim() ?? "";
  const remote = state.confirmation?.remote;
  const requestId = state.confirmation_id ?? "unknown";
  const currentDecision = decisionState?.requestId === requestId
    ? decisionState
    : { phase: "ready" as const, requestId };
  const pending = currentDecision.phase === "submitting";
  const status = currentDecision.phase === "submitting"
    ? currentDecision.decision === "approved"
      ? "承認を反映しています。"
      : currentDecision.decision === "denied"
        ? "拒否を反映しています。"
      : currentDecision.decision === "abort"
        ? "現在のタスクを停止しています。"
        : "実行停止を要求しています。"
    : currentDecision.phase === "failed"
      ? currentDecision.error
      : remote ? "許可はこの操作に適用します。操作を拒否する場合は「許可しない」、タスク全体を止める場合は「タスクを停止」を選んでください。"
        : "実行しない場合、現在のタスクを停止し、次の指示を待ちます。";
  const abortLabel = pending && currentDecision.decision === "abort"
    ? "停止しています…"
    : remote ? "タスクを停止" : "実行せず、指示を変更する";
  const approveLabel = pending && currentDecision.decision === "approved"
    ? "承認しています…"
    : remote ? "この操作を許可" : "実行する";
  const stopLabel = pending && currentDecision.decision === "stop"
    ? "停止しています…"
    : "実行停止";
  const stopAction = !remote && runCanBeCancelled(state)
    ? `<button class="danger-button" data-action="cancel-run" data-permission-action data-focus-key="permission:${escapeHtml(requestId)}:stop" title="現在のタスクへ実行停止を要求" ${pending ? "disabled" : ""}>${stopLabel}</button>`
    : "";
  return `
    <div class="modal-backdrop">
      <section class="modal confirmation permission-confirmation" role="alertdialog" aria-modal="true" aria-labelledby="permission-title" aria-describedby="permission-summary" tabindex="-1" data-permission-id="${escapeHtml(requestId)}" ${pending ? 'aria-busy="true"' : ""}>
        <header class="permission-header">
          <h2 id="permission-title">あなたの承認を待っています</h2>
          ${remote || agentPath ? `<dl class="confirm-details permission-context">
            ${remote ? `<dt>依頼元</dt><dd title="${escapeHtml(remote.requester_label || "登録端末")}">${escapeHtml(remote.requester_label || "登録端末")}</dd><dt>受入場所</dt><dd title="${escapeHtml(remote.target_label)}">${escapeHtml(remote.target_label)}</dd>` : ""}
            ${agentPath ? `<dt>要求元</dt><dd>${renderPermissionAgentIdentity(agentPath, agentTaskName)}</dd>` : ""}
          </dl>` : ""}
        </header>
        <section class="permission-review-body" role="region" aria-label="操作の詳細" tabindex="0" data-focus-key="permission:${escapeHtml(requestId)}:details">
          <div class="confirm-summary" id="permission-summary">${escapeHtml(permissionDetailLabel(confirmation.summary))}</div>
          <dl class="confirm-details"><dt>対象</dt><dd>${escapeHtml(targets)}</dd></dl>
          <div class="confirm-command" aria-label="実行内容">${escapeHtml(details)}</div>
          ${reviewReason ? `<p><strong>確認が必要な理由</strong><br>${escapeHtml(reviewReason)}</p>` : ""}
          <dl class="confirm-details">
            ${remote ? `<dt>依頼元</dt><dd>${escapeHtml(remote.requester_label || "登録端末")}</dd><dt>受入場所</dt><dd>${escapeHtml(remote.target_label)}</dd><dt>受入タスク</dt><dd>${escapeHtml(remote.job_id)}</dd>` : ""}
            <dt>操作前の確認事項</dt><dd>${escapeHtml(risks)}<br><small>実際の動作は、上の操作内容を確認してください。</small></dd>
          </dl>
          ${confirmation.details.length ? `<details><summary>操作情報の原文</summary><pre class="confirm-command">${escapeHtml(confirmation.details.join("\n"))}</pre></details>` : ""}
        </section>
        <footer class="permission-footer">
          <div class="permission-decision-status" role="status" aria-live="polite" tabindex="-1" data-focus-key="permission:${escapeHtml(requestId)}:status">${escapeHtml(status)}</div>
          <div class="modal-actions">
            ${remote ? `<button data-action="deny-permission" data-permission-action data-focus-key="permission:${escapeHtml(requestId)}:deny" ${pending ? "disabled" : "autofocus"}>${pending && currentDecision.decision === "denied" ? "拒否しています…" : "許可しない"}</button>` : ""}
            <button data-action="abort-permission" data-permission-action data-focus-key="permission:${escapeHtml(requestId)}:abort" ${pending ? "disabled" : remote ? "" : "autofocus"}>${abortLabel}</button>
            ${stopAction}
            <button class="send wide-send" data-action="approve-permission" data-permission-action data-focus-key="permission:${escapeHtml(requestId)}:approve" ${pending ? "disabled" : ""}>${approveLabel}</button>
          </div>
        </footer>
      </section>
    </div>
  `;
}

export function renderLocalConfirmation(confirm: LocalConfirmation, pending = false, error = ""): string {
  if (confirm.kind === "verification") {
    const title = confirm.locked ? "形式検証モードはONです" : "形式検証モードをONにしますか？";
    const message = confirm.locked
      ? "この会話ではOFFにできません。OFFで作業するときは、新しい会話を始めてください。"
      : "実験機能です。仕事の質が上がるかは評価中です。Z3やLeanを使って文書やコードを検証するため、通常より時間がかかることがあります。一度ONにすると、この会話ではOFFに戻せません。";
    return `<div class="modal-backdrop">
      <section class="modal confirmation" role="alertdialog" data-modal="formal-verification" aria-modal="true" aria-labelledby="verification-title" aria-describedby="verification-message" tabindex="-1">
        <h2 id="verification-title">${title}</h2>
        <div class="confirm-summary" id="verification-message">${message}${confirm.running && !confirm.locked ? "<br>次の依頼から適用されます。実行中の依頼には影響しません。" : ""}</div>
        <div role="status" class="permission-decision-status">${escapeHtml(error)}</div>
        <div class="modal-actions">
          <button data-action="cancel-local-confirm" ${pending ? "disabled" : "autofocus"}>${confirm.locked ? "閉じる" : "キャンセル"}</button>
          ${confirm.locked ? "" : `<button class="send wide-send" data-action="enable-verification" ${pending ? "disabled" : ""}>ONにする</button>`}
        </div>
      </section>
    </div>`;
  }
  if (confirm.kind === "session_settings_close") {
    return `
      <div class="modal-backdrop">
        <section class="modal confirmation settings-close-confirmation" role="alertdialog" data-modal="session-settings-close-confirmation" aria-modal="true" aria-labelledby="session-settings-close-confirm-title" aria-describedby="session-settings-close-confirm-summary" tabindex="-1" ${pending ? 'aria-busy="true"' : ""}>
          <h2 id="session-settings-close-confirm-title">このチャットの未適用の変更を破棄しますか？</h2>
          <div class="confirm-summary" id="session-settings-close-confirm-summary">チャットの設定を閉じると、未適用の入力は破棄されます。</div>
          <dl class="confirm-details">
            <dt>対象</dt><dd>${escapeHtml(confirm.expectedTarget.rootSessionId)}</dd>
            <dt>影響</dt><dd>保存済みのチャット設定と共通設定はそのまま残ります。</dd>
          </dl>
          <div class="permission-decision-status" role="status" aria-live="polite" tabindex="-1">${pending ? "チャットの設定を閉じています。" : escapeHtml(error)}</div>
          <div class="modal-actions">
            <button data-action="cancel-local-confirm" ${pending ? "disabled" : "autofocus"}>キャンセル</button>
            <button class="danger-button" data-action="confirm-session-settings-discard-close" ${pending ? "disabled" : ""}>${pending ? "閉じています…" : "変更を破棄して閉じる"}</button>
          </div>
        </section>
      </div>
    `;
  }
  if (confirm.kind === "settings_close") {
    const target = confirm.expectedTarget.sessionId
      ? `チャット ${confirm.expectedTarget.sessionId}`
      : `ワークスペース ${confirm.expectedTarget.workspacePath}`;
    return `
      <div class="modal-backdrop">
        <section class="modal confirmation settings-close-confirmation" role="alertdialog" data-modal="settings-close-confirmation" aria-modal="true" aria-labelledby="settings-close-confirm-title" aria-describedby="settings-close-confirm-summary" tabindex="-1" ${pending ? 'aria-busy="true"' : ""}>
          <h2 id="settings-close-confirm-title">未保存の変更を破棄しますか？</h2>
          <div class="confirm-summary" id="settings-close-confirm-summary">設定画面を閉じると、入力中の変更は破棄されます。この操作は元に戻せません。</div>
          <dl class="confirm-details">
            <dt>設定対象</dt><dd>${escapeHtml(target)}</dd>
            <dt>影響</dt><dd>保存済みの設定と実行中のチャットはそのまま残ります。</dd>
          </dl>
          <div class="permission-decision-status" role="status" aria-live="polite" tabindex="-1">${pending ? "設定画面を閉じています。" : escapeHtml(error)}</div>
          <div class="modal-actions">
            <button data-action="cancel-local-confirm" ${pending ? "disabled" : "autofocus"}>キャンセル</button>
            <button class="danger-button" data-action="confirm-settings-discard-close" ${pending ? "disabled" : ""}>${pending ? "閉じています…" : "変更を破棄して閉じる"}</button>
          </div>
        </section>
      </div>
    `;
  }
  const archive = confirm.kind === "archive_session";
  const unarchive = confirm.kind === "unarchive_session";
  const rollback = confirm.kind === "rollback_session";
  const target = confirm.kind === "project" ? "プロジェクト" : "チャット";
  const verb = archive ? "アーカイブ" : unarchive ? "復元" : rollback ? "巻き戻し" : "削除";
  const consequence = archive
    ? "このチャットを通常の一覧から隠します。履歴、実行記録、作業フォルダー内のファイルは削除しません。"
    : unarchive
      ? "このチャットを通常の一覧に戻します。履歴、実行記録、作業フォルダー内のファイルは変更しません。"
    : rollback
      ? "最後の実行で送った最初の依頼、途中の追加指示、回答・実行記録をまとめて履歴から削除し、その実行前の会話に戻します。作業フォルダー内のファイルは元に戻りません。"
    : confirm.kind === "project"
      ? "チャットと履歴を削除します。作業フォルダー内のファイルは残ります。"
      : "このチャットの履歴を削除します。作業フォルダー内のファイルは残ります。";
  const archiveStateChange = archive || unarchive;
  const historyMutation = rollback;
  return `
    <div class="modal-backdrop">
      <section class="modal confirmation" role="alertdialog" aria-modal="true" aria-labelledby="local-confirm-title" aria-describedby="local-confirm-summary" tabindex="-1" ${pending ? 'aria-busy="true"' : ""}>
        <h2 id="local-confirm-title">${target}を${verb}しますか？</h2>
        <div class="confirm-summary" id="local-confirm-summary">${escapeHtml(confirm.title)}</div>
        <dl class="confirm-details">
          <dt>対象</dt><dd>${escapeHtml(confirm.detail)}</dd>
          <dt>影響</dt><dd>${escapeHtml(consequence)}</dd>
        </dl>
        <div class="permission-decision-status" role="status" aria-live="polite" tabindex="-1">${pending ? `${verb}を反映しています。` : escapeHtml(error)}</div>
        <div class="modal-actions">
          <button data-action="cancel-local-confirm" ${pending ? "disabled" : "autofocus"}>キャンセル</button>
          <button class="${archiveStateChange ? "wide-send" : "danger-button"}" data-action="${archiveStateChange ? "confirm-local-archive-state" : historyMutation ? "confirm-local-rollback" : "confirm-local-delete"}" ${pending ? "disabled" : ""}>${pending ? `${verb}しています…` : verb}</button>
        </div>
      </section>
    </div>
  `;
}
