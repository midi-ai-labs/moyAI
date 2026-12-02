// moyAI runs this bundle in QuickJS, which has no browser or Node.js globals.
// Mermaid's parsers need only these few; checking never renders or schedules work.
(function () {
  var noop = function () {};
  if (!globalThis.console) {
    globalThis.console = { log: noop, info: noop, warn: noop, error: noop, debug: noop, trace: noop };
  }
  if (!globalThis.setTimeout) {
    globalThis.setTimeout = function (callback) {
      Promise.resolve().then(callback);
      return 0;
    };
  }
  if (!globalThis.clearTimeout) globalThis.clearTimeout = noop;
  // Parsers clone plain configuration and AST objects only.
  if (!globalThis.structuredClone) {
    globalThis.structuredClone = function (value) {
      return value === undefined ? undefined : JSON.parse(JSON.stringify(value));
    };
  }
  if (!globalThis.TextEncoder) {
    globalThis.TextEncoder = function TextEncoder() {};
    globalThis.TextEncoder.prototype.encode = function (text) {
      var bytes = [];
      for (var character of String(text === undefined ? "" : text)) {
        var code = character.codePointAt(0);
        if (code < 0x80) bytes.push(code);
        else if (code < 0x800) bytes.push(0xc0 | (code >> 6), 0x80 | (code & 63));
        else if (code < 0x10000) bytes.push(0xe0 | (code >> 12), 0x80 | ((code >> 6) & 63), 0x80 | (code & 63));
        else bytes.push(0xf0 | (code >> 18), 0x80 | ((code >> 12) & 63), 0x80 | ((code >> 6) & 63), 0x80 | (code & 63));
      }
      return new Uint8Array(bytes);
    };
  }
})();
