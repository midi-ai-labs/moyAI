import mermaid from "mermaid";

mermaid.initialize({ startOnLoad: false, securityLevel: "strict" });

// Called by src/mermaid.rs once per diagram. Returns JSON so the Rust side reads
// one string whatever Mermaid throws.
globalThis.moyaiMermaidCheck = async (text) => {
  try {
    const result = await mermaid.parse(text);
    return JSON.stringify({ ok: true, diagramType: result.diagramType });
  } catch (error) {
    const message = error && typeof error.message === "string" ? error.message : String(error);
    return JSON.stringify({ ok: false, message });
  }
};
