import { command } from "./api.ts";
import { rowMutationArgs } from "./row_target.ts";
import type { DesktopWebState } from "./types.ts";
import { escapeHtml } from "./utils.ts";

interface Note {
  id: string;
  revision: string;
  title: string;
  detail: string;
  edited: boolean;
  sources: { number: number; author: "user" | "assistant"; at_ms: number }[];
}
const reasons = {
  connection_settings: "元の会話の接続設定を使えません",
  credentials: "接続先の認証を確認できません",
  network: "AIとの通信ができませんでした",
  timeout: "AIの応答が時間内に届きませんでした",
  limit: "接続先の利用上限に達しました",
  provider: "接続先が処理を完了できませんでした",
  reply: "AIの返答を読み取れませんでした",
  evidence: "根拠の発言や対象のメモを確認できませんでした",
  read: "会話やメモを読み取れませんでした",
  save: "整理したメモを保存できませんでした",
};
type Outcome =
  | { kind: "saved"; count: number }
  | { kind: "failed"; reason: keyof typeof reasons }
  | { kind: "empty" | "superseded" };
interface MemoryView {
  enabled: boolean;
  revision: string | null;
  notes: Note[];
  last?: { at_ms: number; outcome: Outcome } | null;
}

function organizationStatus(last: MemoryView["last"]): string {
  if (!last) return "まだ整理の記録はありません。";
  const stamp = new Date(last.at_ms).toLocaleString("ja-JP", { dateStyle: "short", timeStyle: "short" });
  const result = last.outcome;
  const message = result.kind === "saved" ? `${result.count}件を保存しました`
    : result.kind === "empty" ? "新たに残す内容はありませんでした"
    : result.kind === "failed" ? `失敗（${reasons[result.reason]}）`
    : "整理中に変更があったため、結果を反映しませんでした";
  return `前回の整理　${stamp}　${message}`;
}

const historyNotice = "オフにしたりメモリを消したりしても、すでに会話で読んだ内容はその履歴に残ります。";
export function renderMemory(view: MemoryView, project: string | null): string {
  const explanation = project === null
    ? `<p>このPCの同じプロジェクトで、前の会話の決定や訂正を新しい会話に引き継ぎます。初期設定はオンです。</p>
       <p>オンにしてからの仕事が終わり、10分間操作がなければ、会話の発言と回答、メモリの索引をその会話のAIに送って整理します。終了時に残った整理は次の起動後に再開します。接続先によっては利用料がかかります。</p>
       <p>整理の前でも、同じプロジェクトの別の会話から未整理の発言と最後の回答を参照できます。オフにすると整理と次の依頼からの参照を止めます。保存したメモは残ります。</p>
       <button type="button" class="ui-switch-row" data-memory="toggle" role="switch" aria-checked="${view.enabled}" aria-label="プロジェクトのメモリを使う"><span>メモリを使う</span><strong>${view.enabled ? "オン" : "オフ"}</strong><span class="toggle-ui" aria-hidden="true"></span></button>`
    : !view.enabled ? "<p>メモリはオフです。設定の「メモリ」でオンにできます。</p>"
    : `<p>新しい会話の参考に使います。ご自分で直したメモをAIが上書きすることはありません。メモは操作の許可には使いません。</p>
        <p class="memory-result">${escapeHtml(organizationStatus(view.last))}</p>
        ${view.notes.length ? view.notes.map((note, i) => `
          <section data-note="${i}">
            <h3>${escapeHtml(note.title)}</h3>
            <p class="memory-detail">${escapeHtml(note.detail)}</p>
            <small>${note.edited ? "本人が編集済み　" : ""}根拠　${note.sources.map(s => `${s.author === "user" ? "本人" : "AI"}の発言 #${s.number}（${new Date(s.at_ms).toLocaleDateString("ja-JP")}）`).join("、")}</small>
            <footer><button type="button" data-memory="edit">編集</button><button type="button" data-memory="delete">削除</button></footer>
          </section>`).join("") : "<p>まだメモリはありません。</p>"}`;
  return `<header><h2 id="memory-heading">${project === null ? "メモリの設定" : escapeHtml(project) + " のメモリ"}</h2><button type="button" data-memory="close">閉じる</button></header>
     ${explanation}<p class="memory-notice">${historyNotice}</p><div role="status" aria-live="polite"></div>`;
}

// Keep drafts in the local dialog so a refreshed conversation never replaces an edit.
export async function openMemory(state: DesktopWebState, index?: number): Promise<void> {
  if (document.querySelector("dialog.project-memory")) return;
  const row = index === undefined ? null : state.project_rows[index];
  const target = index === undefined ? {} : rowMutationArgs(state, index, row?.project_id);
  if (!target) return;
  const dialog = document.createElement("dialog");
  dialog.className = "project-memory ui";
  dialog.setAttribute("aria-labelledby", "memory-heading");
  const send = (request: Record<string, unknown>) => command<MemoryView>("project_memory", { ...target, request });
  let view = await send({ op: "view" });
  if (document.querySelector("dialog.project-memory")) return;
  let pending = false;
  function draw(): void {
    dialog.innerHTML = renderMemory(view, row?.label ?? null);
  }
  draw();
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  dialog.addEventListener("cancel", event => { if (pending) event.preventDefault(); });
  dialog.addEventListener("keydown", event => event.stopPropagation());
  dialog.addEventListener("click", async event => {
    event.stopPropagation();
    const button = (event.target as Element).closest<HTMLButtonElement>("button[data-memory]");
    if (!button || pending) return;
    const op = button.dataset.memory;
    if (op === "close") { dialog.close(); return; }
    if (op === "cancel") { draw(); return; }
    let request: Record<string, unknown>;
    if (op === "toggle") {
      request = { op: "set", expected: view.revision, enabled: !view.enabled };
    } else {
      const section = button.closest<HTMLElement>("[data-note]");
      if (!section) return;
      const note = view.notes[Number(section.dataset.note)];
      if (!note) return;
      if (op === "edit" || op === "delete") {
        const editor = op === "edit"
          ? `<label>題名<input name="title" value="${escapeHtml(note.title)}"></label>
             <label>本文<textarea rows="6" name="detail">${escapeHtml(note.detail)}</textarea></label>`
          : `<p>「${escapeHtml(note.title)}」を削除しますか？ この操作は取り消せません。</p>`;
        dialog.querySelectorAll("[data-memory=edit],[data-memory=delete]").forEach(b => b.setAttribute("disabled",""));
        section.innerHTML = `${editor}<footer><button type="button" data-memory="cancel">キャンセル</button>
           <button type="button" data-memory="${op === "edit" ? "save" : "remove"}">${op === "edit" ? "保存" : "削除する"}</button></footer>`;
        section.querySelector<HTMLElement>("input,button")?.focus();
        return;
      }
      const identity = { id: note.id, revision: note.revision };
      request = op === "save"
        ? { op: "edit", ...identity, title: section.querySelector("input")!.value, detail: section.querySelector("textarea")!.value }
        : { op: "delete", ...identity };
    }
    pending = true;
    dialog.setAttribute("aria-busy","true");
    try {
      view = await send(request);
      draw();
      dialog.querySelector<HTMLElement>("[role=status]")!.textContent = op === "toggle" ? (view.enabled ? "オンにしました。" : "オフにしました。") : op === "save" ? "保存しました。" : "削除しました。";
      dialog.querySelector<HTMLElement>(op === "toggle" ? "[data-memory=toggle]" : "[data-memory=close]")?.focus();
    } catch (error) {
      dialog.querySelector<HTMLElement>("[role=status]")!.textContent = String(error);
    } finally {
      pending = false;
      dialog.removeAttribute("aria-busy");
    }
  });
  document.body.appendChild(dialog);
  dialog.showModal();
}
