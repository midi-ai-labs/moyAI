import { escapeHtml } from "./utils.ts";

/**
 * Draws ```mermaid blocks as SVG with the bundled Mermaid library.
 *
 * Markdown is rendered to strings synchronously, but Mermaid renders
 * asynchronously. A block therefore renders as a placeholder carrying a key;
 * after each screen render `hydrateMermaidDiagrams` draws pending keys and
 * replaces only those placeholders. Results are cached by source, so the next
 * full render produces the finished diagram directly and nothing flickers.
 * Mermaid runs with securityLevel "strict" and never contacts a server.
 */

type MermaidResult =
  | { readonly status: "ready"; readonly svg: string }
  | { readonly status: "error"; readonly message: string };

/** Distinct sources kept; older results are drawn again when needed. */
const MAX_CACHED_DIAGRAMS = 200;

const keysBySource = new Map<string, string>();
const sourcesByKey = new Map<string, string>();
const results = new Map<string, MermaidResult>();
const queued = new Set<string>();
let nextKey = 1;
let nextRenderId = 1;
let themeVersion = 0;
let renderQueue: Promise<void> = Promise.resolve();
let mermaidModule: Promise<MermaidApi> | null = null;

interface MermaidApi {
  initialize(config: Record<string, unknown>): void;
  render(id: string, text: string): Promise<{ svg: string }>;
}

function keyFor(source: string): string {
  let key = keysBySource.get(source);
  if (key) return key;
  key = `m${nextKey++}`;
  keysBySource.set(source, key);
  sourcesByKey.set(key, source);
  while (keysBySource.size > MAX_CACHED_DIAGRAMS) {
    const [oldestSource, oldestKey] = keysBySource.entries().next().value as [string, string];
    keysBySource.delete(oldestSource);
    sourcesByKey.delete(oldestKey);
    results.delete(oldestKey);
  }
  return key;
}

/** Markup for one closed ```mermaid block. */
export function renderMermaidBlock(source: string): string {
  if (!source.trim()) return `<pre class="md-code"><code></code></pre>`;
  const key = keyFor(source);
  return mermaidFigure(key, source, results.get(key) ?? null);
}

function mermaidFigure(key: string, source: string, result: MermaidResult | null): string {
  const sourceBlock = `<pre class="md-code md-mermaid-source"><code>${escapeHtml(source)}</code></pre>`;
  if (result === null) {
    return `<figure class="md-mermaid" data-mermaid-key="${key}" data-mermaid-state="pending" aria-busy="true">`
      + `<figcaption class="md-mermaid-status">図を描いています…</figcaption>${sourceBlock}</figure>`;
  }
  if (result.status === "error") {
    return `<figure class="md-mermaid" data-mermaid-key="${key}" data-mermaid-state="error">`
      + `<figcaption class="md-mermaid-error" role="note">Mermaidの図を表示できません。記述を確認してください。<span>${escapeHtml(result.message)}</span></figcaption>`
      + `${sourceBlock}</figure>`;
  }
  // The stylesheet keeps wide diagrams from shrinking below a readable size and
  // scrolls them sideways instead; it needs the drawn width to know that size.
  const width = mermaidSvgWidth(result.svg);
  const widthStyle = width === null ? "" : ` style="--mermaid-width: ${width}px"`;
  return `<figure class="md-mermaid" data-mermaid-key="${key}" data-mermaid-state="ready">`
    + `<div class="md-mermaid-diagram" role="img" aria-label="Mermaidの図"${widthStyle}>${result.svg}</div>`
    + `<details class="md-mermaid-details"><summary>Mermaidのソース</summary>${sourceBlock}</details></figure>`;
}

/** Width Mermaid drew the diagram at, from the root `viewBox`; null when absent. */
export function mermaidSvgWidth(svg: string): number | null {
  const viewBox = svg.match(/<svg\b[^>]*?\bviewBox="([^"]*)"/)?.[1];
  const width = Number(viewBox?.trim().split(/[\s,]+/)[2]);
  return Number.isFinite(width) && width > 0 ? Math.ceil(width) : null;
}

function loadMermaid(): Promise<MermaidApi> {
  mermaidModule ??= import("mermaid").then((module) => {
    const mermaid = module.default as unknown as MermaidApi;
    const scheme = window.matchMedia("(prefers-color-scheme: dark)");
    const configure = () => mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      theme: scheme.matches ? "dark" : "neutral",
      suppressErrorRendering: true,
      fontFamily: "inherit",
    });
    configure();
    // A drawn diagram carries its colours, so it is drawn again when Windows changes light and dark.
    scheme.addEventListener("change", () => {
      configure();
      themeVersion += 1;
      results.clear();
      queued.clear();
      document.querySelectorAll<HTMLElement>(".md-mermaid[data-mermaid-key]").forEach((figure) => {
        figure.dataset.mermaidState = "pending";
      });
      hydrateMermaidDiagrams();
    });
    return mermaid;
  });
  return mermaidModule;
}

function settle(key: string, result: MermaidResult): void {
  if (!sourcesByKey.has(key)) return;
  results.set(key, result);
  const source = sourcesByKey.get(key)!;
  // Replace only the placeholders of this diagram that are still on screen.
  document.querySelectorAll<HTMLElement>(`.md-mermaid[data-mermaid-key="${key}"]`).forEach((figure) => {
    if (figure.dataset.mermaidState !== "pending") return;
    const template = document.createElement("template");
    template.innerHTML = mermaidFigure(key, source, result);
    const next = template.content.firstElementChild;
    if (next) figure.replaceWith(next);
  });
}

/** Draws every pending diagram under `root`. Safe to call after each render. */
export function hydrateMermaidDiagrams(root: ParentNode = document): void {
  root.querySelectorAll<HTMLElement>('.md-mermaid[data-mermaid-state="pending"]').forEach((figure) => {
    const key = figure.dataset.mermaidKey ?? "";
    const source = sourcesByKey.get(key);
    if (!source || queued.has(key)) return;
    const cached = results.get(key);
    if (cached) {
      settle(key, cached);
      return;
    }
    queued.add(key);
    // Mermaid keeps global render state, so diagrams are drawn one at a time.
    renderQueue = renderQueue.then(async () => {
      let version = themeVersion;
      try {
        const mermaid = await loadMermaid();
        version = themeVersion;
        const { svg } = await mermaid.render(`moyai-mermaid-${nextRenderId++}`, source);
        // Drawn in the colours before the change; the newer request draws it again.
        if (version !== themeVersion) return;
        settle(key, { status: "ready", svg });
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        settle(key, { status: "error", message: message.split("\n").slice(0, 4).join(" ") });
      } finally {
        if (version === themeVersion) queued.delete(key);
      }
    });
  });
}
