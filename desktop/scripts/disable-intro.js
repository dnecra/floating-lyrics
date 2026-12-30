// Injects Tauri's authoritative "Disable Tips Intro" preference before any
// page script executes, so the overlay never waits for the server or flashes
// a startup tip when disabled.
(function () {
  if (window.__floatingDisableIntroInit) return;
  window.__floatingDisableIntroInit = true;

  const STORAGE_KEY = "lyricScrollerSettings";
  const SESSION_VAL_KEY = "__fl_disable_intro";
  const SESSION_SEARCH_KEY = "__fl_disable_intro_search";
  const CLASS_NAME = "fl-disable-intro";
  const STYLE_ID = "__floating_disable_intro_style";
  const CSS =
    "html." +
    CLASS_NAME +
    " .song-info .card:has(.intro-cover) { display: none !important; }";

  let observer = null;

  function resolveInitial() {
    try {
      const search =
        window.location && typeof window.location.search === "string"
          ? window.location.search
          : "";
      const sessionSearch = window.sessionStorage.getItem(SESSION_SEARCH_KEY);
      const sessionVal = window.sessionStorage.getItem(SESSION_VAL_KEY);
      if (
        sessionSearch === search &&
        (sessionVal === "1" || sessionVal === "0")
      ) {
        return sessionVal === "1";
      }
      const param = new URLSearchParams(search).get("disable_intro");
      if (param === "1") return true;
      if (param === "0") return false;
    } catch {}
    return Boolean(window.__FLOATING_LYRICS_INITIAL_DISABLE_INTRO__);
  }

  function syncSessionStorage(disabled) {
    try {
      const search =
        window.location && typeof window.location.search === "string"
          ? window.location.search
          : "";
      window.sessionStorage.setItem(SESSION_VAL_KEY, disabled ? "1" : "0");
      window.sessionStorage.setItem(SESSION_SEARCH_KEY, search);
    } catch {}
  }

  function syncLocalStorage(disabled) {
    try {
      const raw = window.localStorage.getItem(STORAGE_KEY);
      let parsed = {};
      if (raw) {
        const candidate = JSON.parse(raw);
        if (
          candidate &&
          typeof candidate === "object" &&
          !Array.isArray(candidate)
        ) {
          parsed = candidate;
        }
      }
      if (parsed.disableIntro !== disabled) {
        parsed.disableIntro = disabled;
        window.localStorage.setItem(STORAGE_KEY, JSON.stringify(parsed));
      }
    } catch {}
  }

  function applyDom(disabled) {
    const root = document.documentElement;
    if (!root) return false;
    root.classList.toggle(CLASS_NAME, disabled);
    const head = document.head || root;
    if (!document.getElementById(STYLE_ID)) {
      const style = document.createElement("style");
      style.id = STYLE_ID;
      style.textContent = CSS;
      head.insertBefore(style, head.firstChild);
    }
    return Boolean(document.head);
  }

  function applyDisableIntro(disabled) {
    const next = Boolean(disabled);
    window.__FLOATING_LYRICS_DISABLE_INTRO__ = next;
    syncSessionStorage(next);
    syncLocalStorage(next);
    applyDom(next);
    if (typeof window.toggleDisableIntro === "function") {
      try {
        window.toggleDisableIntro(next);
      } catch {}
    }
    return next;
  }

  window.__floatingLyricsApplyDisableIntro = applyDisableIntro;

  const initial = resolveInitial();
  window.__FLOATING_LYRICS_DISABLE_INTRO__ = initial;
  syncSessionStorage(initial);
  syncLocalStorage(initial);

  function finishDom() {
    if (
      applyDom(Boolean(window.__FLOATING_LYRICS_DISABLE_INTRO__)) &&
      observer
    ) {
      observer.disconnect();
      observer = null;
    }
  }

  if (!applyDom(initial)) {
    observer = new MutationObserver(finishDom);
    observer.observe(document, { childList: true, subtree: true });
    document.addEventListener(
      "DOMContentLoaded",
      () => {
        applyDom(Boolean(window.__FLOATING_LYRICS_DISABLE_INTRO__));
        if (observer) {
          observer.disconnect();
          observer = null;
        }
      },
      { once: true }
    );
  }
})();
