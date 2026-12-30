import { escapeHtml } from "./utils.ts";
import { renderMermaidBlock } from "./mermaid_render.ts";

export interface MarkdownRenderOptions {
  /**
   * Workspace-relative folder that relative links start from: the folder of a
   * Markdown file shown in a file tab, or "" (the workspace root) for chat text.
   */
  readonly linkBase?: string;
}

export function renderMarkdown(value: string, options: MarkdownRenderOptions = {}): string {
  const lines = value.replace(/\r\n/g, "\n").split("\n");
  const inline = (text: string) => renderInlineMarkdown(text, options);
  let html = "";
  let paragraph: string[] = [];
  const lists: { indent: number; tag: "ul" | "ol" }[] = [];
  let quoteLines: string[] = [];
  let table: { headers: string[]; rows: string[][] } | null = null;
  let codeLines: string[] = [];
  let fence: { indent: number; length: number; language: string } | null = null;

  const flushParagraph = () => {
    if (paragraph.length === 0) return;
    html += `<p>${inline(paragraph.join("\n"))}</p>`;
    paragraph = [];
  };
  const closeList = () => { html += `</li></${lists.pop()!.tag}>`; };
  const flushQuote = () => {
    if (quoteLines.length === 0) return;
    html += `<blockquote>${quoteLines.map((line) => `<p>${inline(line)}</p>`).join("")}</blockquote>`;
    quoteLines = [];
  };
  const renderTable = (headers: string[], bodyRows: string[][]) =>
    `<div class="md-table-wrap"><table class="md-table"><thead><tr>${headers
      .map((cell) => `<th>${inline(cell)}</th>`)
      .join("")}</tr></thead><tbody>${bodyRows
      .map(
        (row) =>
          `<tr>${headers
            .map((_, index) => `<td>${inline(row[index] ?? "")}</td>`)
            .join("")}</tr>`
      )
      .join("")}</tbody></table></div>`;
  const flushTextBlocks = () => {
    if (table) {
      html += renderTable(table.headers, table.rows);
      table = null;
    }
    flushParagraph();
    flushQuote();
  };

  for (let index = 0; index < lines.length; index++) {
    const line = lines[index];
    const trimmed = line.trim();
    const indent = line.length - line.trimStart().length;
    if (fence) {
      if (/^`{3,}$/.test(trimmed) && trimmed.length >= fence.length) {
        // Only a closed block becomes a diagram, so a streaming answer shows
        // the diagram source until the block is complete.
        html += fence.language === "mermaid"
          ? renderMermaidBlock(codeLines.join("\n"))
          : `<pre class="md-code"><code>${escapeHtml(codeLines.join("\n"))}</code></pre>`;
        codeLines = [];
        fence = null;
      } else {
        codeLines.push(line.slice(Math.min(indent, fence.indent)));
      }
      continue;
    }
    if (trimmed.length === 0) {
      flushTextBlocks();
      continue;
    }
    // `- - -` and `* * *` would otherwise read as a list item that starts with a marker.
    const divider = /^(?:-[ \t]*){3,}$|^(?:\*[ \t]*){3,}$|^(?:_[ \t]*){3,}$/.test(trimmed);
    const item = divider ? null : trimmed.match(/^(?:([-*+])|(\d{1,9})[.)])\s+(.*)$/);
    if (item) {
      flushTextBlocks();
      const tag = item[1] ? "ul" : "ol";
      while (lists.length && lists.at(-1)!.indent > indent) closeList();
      if (lists.at(-1)?.indent === indent && lists.at(-1)!.tag !== tag) closeList();
      if (lists.at(-1)?.indent === indent) {
        html += "</li>";
      } else {
        const start = tag === "ol" && Number(item[2]) !== 1 ? ` start="${Number(item[2])}"` : "";
        html += `<${tag}${start}>`;
        lists.push({ indent, tag });
      }
      html += `<li>${inline(item[3])}`;
      continue;
    }
    if (lists.length && indent <= lists.at(-1)!.indent) {
      flushTextBlocks();
      while (lists.length && indent <= lists.at(-1)!.indent) closeList();
    }
    const opening = trimmed.match(/^(`{3,})([^`]*)$/);
    if (opening) {
      flushTextBlocks();
      const language = opening[2].trim().split(/\s+/)[0]?.toLowerCase() ?? "";
      fence = { indent, length: opening[1].length, language };
      continue;
    }
    if (divider) {
      flushTextBlocks();
      html += '<hr class="md-divider">';
      continue;
    }
    if (table) {
      const row = parseTableRow(trimmed);
      if (row.length) {
        table.rows.push(row);
        continue;
      }
      flushTextBlocks();
    }
    if (trimmed.includes("|") && lines[index + 1]?.includes("|")) {
      const headers = parseTableRow(trimmed);
      const alignment = parseTableRow(lines[index + 1]);
      if (headers.length === alignment.length && isAlignmentRow(alignment)) {
        flushTextBlocks();
        table = { headers, rows: [] };
        index++;
        continue;
      }
    }
    const heading = trimmed.match(/^(#{1,6})\s+(.+)$/);
    if (heading) {
      flushTextBlocks();
      const level = Math.min(6, heading[1].length + 2);
      html += `<h${level}>${inline(heading[2])}</h${level}>`;
      continue;
    }
    const quote = trimmed.match(/^>\s?(.*)$/);
    if (quote) {
      flushParagraph();
      quoteLines.push(quote[1]);
      continue;
    }
    flushQuote();
    paragraph.push(lists.length ? trimmed : line);
  }

  if (fence) {
    // An unclosed block (for example while an answer is streaming) stays code.
    html += `<pre class="md-code"><code>${escapeHtml(codeLines.join("\n"))}</code></pre>`;
  }
  flushTextBlocks();
  while (lists.length) closeList();
  return html || `<p>${escapeHtml(value)}</p>`;
}

function parseTableRow(line: string): string[] {
  const text = line.trim();
  if (!text.includes("|")) return [];
  const cells: string[] = [];
  let cell = "";
  let backslashes = 0;
  for (const char of text) {
    if (char === "|") {
      if (backslashes % 2 === 1) {
        cell = cell.slice(0, -1) + "|";
      } else {
        cells.push(cell.trim());
        cell = "";
      }
    } else {
      cell += char;
    }
    backslashes = char === "\\" ? backslashes + 1 : 0;
  }
  if (!cells.length) return [];
  if (text.startsWith("|")) cells.shift();
  if (cell.length) cells.push(cell.trim());
  return cells;
}

function isAlignmentRow(row: string[]): boolean {
  return row.length > 0 && row.every((cell) => /^:?-{3,}:?$/.test(cell.trim()));
}

function renderInlineMarkdown(value: string, options: MarkdownRenderOptions): string {
  let cursor = 0;
  let html = "";
  while (cursor < value.length) {
    const token = nextInlineToken(value, cursor);
    if (!token) {
      html += escapeHtml(value.slice(cursor));
      break;
    }
    html += escapeHtml(value.slice(cursor, token.start));
    if (token.kind === "code") {
      html += `<code>${escapeHtml(token.content)}</code>`;
    } else if (token.kind === "link") {
      const href = safeMarkdownHref(token.href);
      const filePath = href ? null : workspaceFileLinkPath(token.href, options.linkBase ?? "");
      html += href
        ? `<a href="${escapeHtml(href)}"${href.startsWith("#") ? "" : ' data-markdown-web-link rel="noreferrer"'}>${renderInlineMarkdown(token.content, options)}</a>`
        : filePath
          ? `<a href="#" class="md-file-link" data-action="open-file-view" data-value="${escapeHtml(filePath)}" title="${escapeHtml(`${filePath} を右側で開く`)}">${renderInlineMarkdown(token.content, options)}</a>`
          : renderInlineMarkdown(token.content, options);
    } else {
      html += `<${token.kind}>${renderInlineMarkdown(token.content, options)}</${token.kind}>`;
    }
    cursor = token.end;
  }
  return html;
}

/**
 * The workspace path a relative link points at, resolved against `linkBase`.
 * Absolute paths are passed through. Rust decides whether the path may be
 * shown; this only rejects what cannot be a file path, such as URL schemes.
 */
export function workspaceFileLinkPath(href: string, linkBase: string): string | null {
  let target = href.trim();
  if (!target || target.startsWith("#") || target.startsWith("//")) return null;
  const windowsDrive = /^[a-zA-Z]:[\\/]/.test(target);
  if (!windowsDrive && /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(target)) return null;
  target = target.split("#")[0].split("?")[0];
  try {
    target = decodeURI(target);
  } catch {
    // Keep the literal text when it is not valid percent-encoding.
  }
  target = target.replace(/\\/g, "/").replace(/:\d+(?::\d+)?$/, "");
  if (!target) return null;
  if (windowsDrive || target.startsWith("/")) return target;
  const segments = linkBase ? linkBase.replace(/\\/g, "/").split("/").filter(Boolean) : [];
  for (const segment of target.split("/")) {
    if (segment === "" || segment === ".") continue;
    if (segment === ".." && segments.length > 0 && segments.at(-1) !== "..") segments.pop();
    else segments.push(segment);
  }
  return segments.length > 0 ? segments.join("/") : null;
}

type InlineToken =
  | { kind: "code"; start: number; end: number; content: string }
  | { kind: "strong" | "em" | "del"; start: number; end: number; content: string }
  | { kind: "link"; start: number; end: number; content: string; href: string };

function nextInlineToken(value: string, cursor: number): InlineToken | null {
  const candidates = [
    delimitedInlineToken(value, cursor, "`", "code"),
    delimitedInlineToken(value, cursor, "**", "strong"),
    delimitedInlineToken(value, cursor, "__", "strong"),
    matchedInlineToken(value, cursor, /(?<!\*)\*(?![\s*])([^*]+?)(?<!\s)\*(?!\*)/g, "em"),
    matchedInlineToken(value, cursor, /~~(?![\s~])([^~]+?)(?<!\s)~~/g, "del"),
    markdownLinkToken(value, cursor),
  ].filter((candidate): candidate is InlineToken => candidate !== null);
  candidates.sort((left, right) => left.start - right.start || inlineTokenPriority(left) - inlineTokenPriority(right));
  return candidates[0] ?? null;
}

function matchedInlineToken(value: string, cursor: number, expression: RegExp, kind: "em" | "del"): InlineToken | null {
  expression.lastIndex = cursor;
  const match = expression.exec(value);
  return match ? { kind, start: match.index, end: expression.lastIndex, content: match[1] } : null;
}

function delimitedInlineToken(
  value: string,
  cursor: number,
  delimiter: string,
  kind: "code" | "strong",
): InlineToken | null {
  let start = value.indexOf(delimiter, cursor);
  while (start >= 0) {
    const end = value.indexOf(delimiter, start + delimiter.length);
    if (end >= 0) {
      return {
        kind,
        start,
        end: end + delimiter.length,
        content: value.slice(start + delimiter.length, end),
      };
    }
    start = value.indexOf(delimiter, start + delimiter.length);
  }
  return null;
}

function markdownLinkToken(value: string, cursor: number): InlineToken | null {
  const expression = /\[([^\]]+)\]\(([^)\s]+)\)/g;
  expression.lastIndex = cursor;
  const match = expression.exec(value);
  if (!match || match.index > 0 && value[match.index - 1] === "!") return null;
  return {
    kind: "link",
    start: match.index,
    end: match.index + match[0].length,
    content: match[1],
    href: match[2],
  };
}

function safeMarkdownHref(value: string): string | null {
  const trimmed = value.trim();
  if (trimmed.startsWith("#")) return trimmed;
  try {
    const parsed = new URL(trimmed);
    return ["http:", "https:"].includes(parsed.protocol) && !parsed.username && !parsed.password ? trimmed : null;
  } catch {
    return null;
  }
}

function inlineTokenPriority(token: InlineToken): number {
  if (token.kind === "strong") return 0;
  if (token.kind === "code") return 1;
  return 2;
}
