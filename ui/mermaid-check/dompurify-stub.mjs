// DOMPurify needs a DOM. The checker only parses diagram text and never renders
// HTML, so sanitization is not needed here. Desktop rendering uses the real
// DOMPurify through Mermaid's normal bundle.
const DOMPurify = {
  isSupported: false,
  sanitize: (value) => value,
  addHook() {},
  removeHook() {},
  removeHooks() {},
  removeAllHooks() {},
  setConfig() {},
  clearConfig() {},
};

export default DOMPurify;
