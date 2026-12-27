// Forces the lyrics page transparent before its first paint.
//
// The page paints `html { background: var(--bg) }` (opaque, near black) until
// the Svelte app mounts and adds its `embedded` class, and it renders an
// ambient background layer that is only meant for the browser. This runs as a
// WebView initialization script - before any page script - injects the CSS rule
// once, and disconnects its bootstrap observer immediately after mount.
(function () {
  if (window.__floatingTransparentBgInit) return;
  window.__floatingTransparentBgInit = true;

  const STYLE_ID = "__floating_transparent_bg";
  const AMBIENT = "#ambient-bg, .ambient-bg, [id*='ambient'], [class*='ambient-bg']";
  const CSS =
    "html, body { background: transparent !important; background-color: transparent !important; }" +
    "html { color-scheme: normal !important; }" +
    AMBIENT +
    " { display: none !important; visibility: hidden !important; opacity: 0 !important; }";

  let observer = null;

  function apply() {
    const root = document.documentElement;
    if (!root) return false;

    root.style.setProperty("background", "transparent", "important");
    root.style.setProperty("background-color", "transparent", "important");
    if (document.body) {
      document.body.style.setProperty("background", "transparent", "important");
      document.body.style.setProperty("background-color", "transparent", "important");
    }

    const head = document.head || root;
    if (!document.getElementById(STYLE_ID)) {
      const style = document.createElement("style");
      style.id = STYLE_ID;
      style.textContent = CSS;
      head.insertBefore(style, head.firstChild);
    }

    return Boolean(document.head && document.body);
  }

  function finish() {
    if (apply() && observer) {
      observer.disconnect();
      observer = null;
    }
  }

  if (!apply()) {
    observer = new MutationObserver(finish);
    observer.observe(document, { childList: true, subtree: true });
    document.addEventListener(
      "DOMContentLoaded",
      () => {
        apply();
        if (observer) {
          observer.disconnect();
          observer = null;
        }
      },
      { once: true }
    );
  }
})();
