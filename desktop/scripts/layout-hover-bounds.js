// Reports the hover zones' rectangles to the wrapper, for hide-on-hover.
// Injected into the lyrics page by src/hover.rs; the wrapper compares the
// rectangles with the global cursor position.
//
// Two zones count as hovering:
//  - the rendered lyric area (.lyric-region), using stage-relative dataset.top/bottom
//    published by the layout engine so empty column padding is excluded.
//  - the visible song-info card (.song-info), ignoring the zero-sized layout cell
//    and counting only the visible cover/text (or the lyric-change loader).
//
// Uses targeted ResizeObserver + narrow attribute observers instead of a global
// subtree MutationObserver or 180ms setInterval, avoiding forced reflows during
// lyric line/word animations.
(function () {
  if (window.__layoutHoverBoundsInit) return;

  function getInvoke() {
    const internals = window.__TAURI_INTERNALS__;
    if (internals && typeof internals.invoke === "function") return internals.invoke;
    const tauri = window.__TAURI__;
    if (tauri && tauri.core && typeof tauri.core.invoke === "function") {
      return tauri.core.invoke;
    }
    return null;
  }

  const invoke = getInvoke();
  if (!invoke) return;
  window.__layoutHoverBoundsInit = true;

  let lastSent = null;
  let rafPending = false;
  let observedRegion = null;
  let observedStage = null;
  let observedInfo = null;
  let observedWindow = null;
  let observedBody = null;

  function liveRegion() {
    const active = document.querySelector(".deck:not([inert]) .lyric-region");
    if (active) return active;
    const regions = document.querySelectorAll(".lyric-region");
    return regions.length ? regions[regions.length - 1] : null;
  }

  function findSongInfo() {
    return (
      document.querySelector('[data-hover-area="song-info"]') ||
      document.querySelector(".song-info")
    );
  }

  function lyricRect() {
    const el = liveRegion();
    if (!el) return null;

    const stage = el.closest(".lyric-container");
    if (stage && stage.classList.contains("waiting")) return null;

    const rect = el.getBoundingClientRect();
    if (!(rect.width > 0)) return null;
    if (stage && (el.dataset.top != null || el.dataset.bottom != null)) {
      if (!el.childElementCount) return null;
      const top = Number(el.dataset.top);
      const bottom = Number(el.dataset.bottom);
      if (!Number.isFinite(top) || !Number.isFinite(bottom)) return null;
      const height = Math.max(0, bottom - top);
      if (!(height > 0)) return null;
      const stageRect = stage.getBoundingClientRect();
      return {
        x: rect.left,
        y: stageRect.top + top,
        width: rect.width,
        height,
      };
    }
    if (!el.childElementCount || !(rect.height > 0)) return null;
    return {
      x: rect.left,
      y: rect.top,
      width: rect.width,
      height: rect.height,
    };
  }

  function includeRect(box, el) {
    if (!el) return box;
    const rect = el.getBoundingClientRect();
    if (!(rect.width > 0) || !(rect.height > 0)) return box;
    if (!box) return { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom };
    box.left = Math.min(box.left, rect.left);
    box.top = Math.min(box.top, rect.top);
    box.right = Math.max(box.right, rect.right);
    box.bottom = Math.max(box.bottom, rect.bottom);
    return box;
  }

  function songInfoRect() {
    const info = findSongInfo();
    if (!info) return null;

    const away = info.dataset.away === "true";
    const changing = info.dataset.changing === "true";
    let box = null;

    // The card steps aside while the control bar is open; only count it while visible.
    if (!away) {
      const parts = info.querySelectorAll(".cards .album-cover, .cards .song-text");
      for (let i = 0; i < parts.length; i++) box = includeRect(box, parts[i]);
    }
    // The lyric-change loader takes the card's spot while a new version is fetched.
    if (changing) {
      const loaders = info.querySelectorAll(".lyrics-loader[data-visible='true'] .loader-card");
      for (let j = 0; j < loaders.length; j++) box = includeRect(box, loaders[j]);
    }
    if (!box) return null;

    return {
      x: box.left,
      y: box.top,
      width: Math.max(0, box.right - box.left),
      height: Math.max(0, box.bottom - box.top),
    };
  }

  function emitBounds(rects) {
    const key = rects
      .map((rect) =>
        [
          Math.round(rect.x * 100),
          Math.round(rect.y * 100),
          Math.round(rect.width * 100),
          Math.round(rect.height * 100),
        ].join(",")
      )
      .join(";");
    if (lastSent === key) return;
    lastSent = key;
    invoke("update_layout_container_bounds", { rects }).catch(() => {});
  }

  function pushBounds() {
    // When the page is hidden (playback paused or manually paused), clear hover
    // zones so the desktop hover controller restores window alpha to 255 and
    // never keeps the overlay invisible after playback resumes.
    if (document.body && document.body.classList.contains("lyrics-window-hidden")) {
      emitBounds([]);
      return;
    }
    const rects = [];
    const lyrics = lyricRect();
    if (lyrics) rects.push(lyrics);
    const songInfo = songInfoRect();
    if (songInfo) rects.push(songInfo);
    emitBounds(rects);
  }

  function schedulePush() {
    if (rafPending) return;
    rafPending = true;
    requestAnimationFrame(() => {
      rafPending = false;
      rebindTargets();
      pushBounds();
    });
  }

  const resizeObserver =
    typeof ResizeObserver === "function" ? new ResizeObserver(schedulePush) : null;
  const regionAttrObserver = new MutationObserver(schedulePush);
  const stageAttrObserver = new MutationObserver(schedulePush);
  const infoAttrObserver = new MutationObserver(schedulePush);
  const deckObserver = new MutationObserver(schedulePush);
  const bodyAttrObserver = new MutationObserver(schedulePush);

  function observeResize(el) {
    if (resizeObserver && el) resizeObserver.observe(el);
  }

  function rebindTargets() {
    const region = liveRegion();
    const stage = region ? region.closest(".lyric-container") : null;
    const info = findSongInfo();
    const win = document.querySelector(".window");

    if (document.body && document.body !== observedBody) {
      bodyAttrObserver.disconnect();
      bodyAttrObserver.observe(document.body, {
        attributes: true,
        attributeFilter: ["class"],
      });
      observedBody = document.body;
    }

    if (win && win !== observedWindow) {
      deckObserver.disconnect();
      deckObserver.observe(win, {
        childList: true,
        attributes: true,
        attributeFilter: ["data-pos", "data-vpos", "style"],
      });
      observedWindow = win;
      observeResize(win);
    }

    if (region !== observedRegion) {
      regionAttrObserver.disconnect();
      if (resizeObserver && observedRegion) {
        resizeObserver.unobserve(observedRegion);
      }
      observedRegion = region;
      if (region) {
        regionAttrObserver.observe(region, {
          attributes: true,
          attributeFilter: ["data-top", "data-bottom"],
        });
        observeResize(region);
      }
    }

    if (stage !== observedStage) {
      stageAttrObserver.disconnect();
      if (resizeObserver && observedStage) {
        resizeObserver.unobserve(observedStage);
      }
      observedStage = stage;
      if (stage) {
        stageAttrObserver.observe(stage, {
          attributes: true,
          attributeFilter: ["class"],
        });
        observeResize(stage);
      }
    }

    if (info !== observedInfo) {
      infoAttrObserver.disconnect();
      if (observedInfo) {
        observedInfo.removeEventListener("transitionend", schedulePush);
      }
      observedInfo = info;
      if (info) {
        infoAttrObserver.observe(info, {
          attributes: true,
          attributeFilter: ["data-away", "data-changing", "data-pos", "data-vpos"],
        });
        const loader = info.querySelector(".lyrics-loader");
        if (loader) {
          infoAttrObserver.observe(loader, {
            attributes: true,
            attributeFilter: ["data-visible"],
          });
        }
        info.addEventListener("transitionend", schedulePush, { passive: true });
        observeResize(info);
        const cards = info.querySelector(".cards");
        observeResize(cards);
      }
    }
  }

  // Bootstrap watcher only while the Svelte root (.window) has not mounted yet.
  function watchInitialMount() {
    if (document.querySelector(".window")) {
      rebindTargets();
      pushBounds();
      return;
    }
    const boot = new MutationObserver(() => {
      if (document.querySelector(".window")) {
        boot.disconnect();
        schedulePush();
      }
    });
    if (document.body) {
      boot.observe(document.body, { childList: true, subtree: true });
    } else {
      document.addEventListener("DOMContentLoaded", watchInitialMount, { once: true });
    }
  }

  window.__pushLayoutHoverBounds = function () {
    rebindTargets();
    pushBounds();
  };

  window.addEventListener("resize", schedulePush, { passive: true });
  window.addEventListener("load", schedulePush, { once: true });
  watchInitialMount();
  // One delayed pass after fonts/initial layout settle.
  setTimeout(schedulePush, 350);
})();
