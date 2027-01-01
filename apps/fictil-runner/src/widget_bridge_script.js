(() => {
  if (window !== window.top) return;
  if (Object.prototype.hasOwnProperty.call(window, "__fictilWidgetCmd")) return;

  const NONCE = "__FICTIL_NONCE__";
  let widgetTitle = __FICTIL_WIDGET_TITLE__;
  let widgetLayer = "__FICTIL_WIDGET_LAYER__"; // "desktop" | "top"
  let widgetLocked = __FICTIL_WIDGET_LOCKED__;
  let widgetOpacity = Number("__FICTIL_WIDGET_OPACITY__") || 0.92;
  let initialTokens = __FICTIL_THEME_TOKENS__;

  const MAX_MSG_LEN = 1024;
  const MAX_TEXT_LEN = 200;
  const SENSITIVE_PARAM_RE = /(key|token|secret|auth|passw|sig|credential|session)/i;
  const URL_USERINFO_RE = /^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)[^/@\s]+@/;

  const postMsg =
    window.chrome &&
    window.chrome.webview &&
    typeof window.chrome.webview.postMessage === "function"
      ? window.chrome.webview.postMessage.bind(window.chrome.webview)
      : null;
  const jsonStringify = JSON.stringify;
  const objCreate = Object.create;
  const objKeys = Object.keys;
  const isArray = Array.isArray;
  const hasOwn = Function.prototype.call.bind(Object.prototype.hasOwnProperty);
  const origConsoleError =
    console && typeof console.error === "function"
      ? console.error.bind(console)
      : null;
  const origFetch =
    typeof window.fetch === "function" ? window.fetch.bind(window) : null;
  const getComputed =
    typeof window.getComputedStyle === "function"
      ? window.getComputedStyle.bind(window)
      : null;

  function truncate(value, max) {
    const str = value == null ? "" : String(value);
    return str.length > max ? str.slice(0, max) : str;
  }

  function sanitizeUrl(raw) {
    if (raw == null || raw === "") return "";
    const input = String(raw);
    try {
      const u = new URL(input, window.location.href);
      u.username = "";
      u.password = "";
      if (u.search && u.search.length > 1) {
        const parts = u.search.slice(1).split("&").map((p) => {
          const eq = p.indexOf("=");
          if (eq <= 0) return p;
          const k = p.slice(0, eq);
          return SENSITIVE_PARAM_RE.test(k) ? k + "=[REDACTED]" : p;
        });
        return truncate(u.origin + u.pathname + "?" + parts.join("&"), MAX_MSG_LEN);
      }
      return truncate(u.origin + u.pathname, MAX_MSG_LEN);
    } catch (_) {
      return truncate(input.replace(URL_USERINFO_RE, "$1"), MAX_MSG_LEN);
    }
  }

  function cloneNullProto(src) {
    if (src == null || typeof src !== "object") return src;
    if (isArray(src)) return src.map(cloneNullProto);
    const out = objCreate(null);
    const keys = objKeys(src);
    for (let i = 0; i < keys.length; i++) {
      const k = keys[i];
      if (k !== "__proto__" && hasOwn(src, k)) {
        out[k] = cloneNullProto(src[k]);
      }
    }
    return out;
  }

  function send(type, fields) {
    if (!postMsg) return;
    try {
      const payload = objCreate(null);
      if (fields && typeof fields === "object") {
        const keys = objKeys(fields);
        for (let i = 0; i < keys.length; i++) {
          const k = keys[i];
          if (k !== "__proto__" && hasOwn(fields, k)) {
            payload[k] = cloneNullProto(fields[k]);
          }
        }
      }
      payload.__fictil_widget = true;
      payload.nonce = NONCE;
      payload.type = type;
      postMsg(jsonStringify(payload));
    } catch (_) {}
  }

  function setStyles(el, styles) {
    const keys = objKeys(styles);
    for (let i = 0; i < keys.length; i++) {
      el.style[keys[i]] = styles[keys[i]];
    }
  }

  function applyThemeTokens(tokens) {
    const root = document.documentElement;
    if (!root) return;
    root.style.setProperty("--fictil-widget-opacity", String(widgetOpacity));
    if (!tokens || typeof tokens !== "object") return;
    if (tokens.glass_tint) root.style.setProperty("--fictil-glass-tint", tokens.glass_tint);
    if (tokens.accent) root.style.setProperty("--fictil-accent", tokens.accent);
    if (tokens.accent_soft) root.style.setProperty("--fictil-accent-soft", tokens.accent_soft);
    if (tokens.surface) root.style.setProperty("--fictil-surface", tokens.surface);
    if (tokens.ink) root.style.setProperty("--fictil-ink", tokens.ink);
    if (tokens.border) root.style.setProperty("--fictil-border", tokens.border);
  }

  function applyOpacity(val) {
    widgetOpacity = Math.max(0.3, Math.min(1.0, Number(val) || 0.92));
    if (document.documentElement) {
      document.documentElement.style.setProperty("--fictil-widget-opacity", String(widgetOpacity));
      document.documentElement.style.opacity = String(widgetOpacity);
    }
  }

  // Error capture (identical schema to standalone bridge_script.js)
  function reportError(kind, message, source, status) {
    send("browser_error", {
      entry: {
        kind,
        message: truncate(message, MAX_MSG_LEN),
        source: source ? sanitizeUrl(source) : null,
        status: typeof status === "number" ? status : null,
        timestamp_ms: Date.now(),
      },
    });
  }

  if (origConsoleError) {
    try {
      console.error = function (...args) {
        try {
          const msg = args
            .map((a) => (a && typeof a === "object" && a.message ? a.message : String(a)))
            .join(" ");
          reportError("console_error", msg, window.location.href, null);
        } catch (_) {}
        return origConsoleError.apply(console, args);
      };
    } catch (_) {}
  }

  window.addEventListener("error", (ev) => {
    try {
      reportError(
        "runtime_error",
        ev.message || "Unhandled script error",
        ev.filename || window.location.href,
        null
      );
    } catch (_) {}
  });

  window.addEventListener("unhandledrejection", (ev) => {
    try {
      const r = ev.reason;
      const msg = r && typeof r === "object" && r.message ? r.message : String(r || "Unhandled rejection");
      reportError("unhandled_rejection", msg, window.location.href, null);
    } catch (_) {}
  });

  if (origFetch) {
    try {
      window.fetch = function (input, init) {
        const reqUrl = typeof input === "string" ? input : (input && input.url) || "";
        return origFetch(input, init).then(
          (res) => {
            if (res && res.status >= 400) {
              reportError("network_error", "HTTP " + res.status + " " + res.statusText, reqUrl, res.status);
            }
            return res;
          },
          (err) => {
            reportError("network_error", err && err.message ? err.message : "Network request failed", reqUrl, null);
            throw err;
          }
        );
      };
    } catch (_) {}
  }

  // Isolated Shadow DOM hover frosted top bar + element picker + flash ring (CSSOM only, zero <style> tags)
  const host = document.createElement("div");
  host.id = "__fictil_widget_host__";
  host.setAttribute("data-fictil-bridge", "");
  setStyles(host, {
    position: "fixed",
    inset: "0",
    width: "0",
    height: "0",
    overflow: "visible",
    pointerEvents: "none",
    zIndex: "2147483647",
    margin: "0",
    padding: "0",
  });
  const shadow = host.attachShadow({ mode: "closed" });

  // Flash ring for attention highlight when user clicks an already-active widget app
  const flashRing = document.createElement("div");
  setStyles(flashRing, {
    position: "fixed",
    inset: "1px",
    borderRadius: "16px",
    border: "2px solid rgba(184, 74, 39, 0.92)",
    boxShadow: "0 0 0 2px rgba(184, 74, 39, 0.28)",
    opacity: "0",
    pointerEvents: "none",
    transition: "opacity 220ms ease",
  });
  shadow.appendChild(flashRing);

  // Top 28px hover sensor & frosted control strip
  const barWrap = document.createElement("div");
  setStyles(barWrap, {
    position: "fixed",
    top: "0",
    left: "0",
    right: "0",
    height: "28px",
    display: "flex",
    alignItems: "center",
    justifyContent: "space-between",
    padding: "0 6px 0 10px",
    boxSizing: "border-box",
    background: "rgba(28, 24, 22, 0.72)",
    backdropFilter: "blur(14px)",
    WebkitBackdropFilter: "blur(14px)",
    color: "#faf5f0",
    fontFamily: '"Segoe UI", system-ui, -apple-system, sans-serif',
    fontSize: "11px",
    borderBottom: "1px solid rgba(255, 255, 255, 0.14)",
    borderTopLeftRadius: "14px",
    borderTopRightRadius: "14px",
    opacity: "0",
    transform: "translateY(-4px)",
    transition: "opacity 160ms ease, transform 160ms ease",
    pointerEvents: "none",
    userSelect: "none",
    WebkitUserSelect: "none",
  });

  const dragZone = document.createElement("div");
  setStyles(dragZone, {
    display: "flex",
    alignItems: "center",
    gap: "6px",
    flex: "1",
    minWidth: "0",
    height: "100%",
    cursor: widgetLocked ? "default" : "grab",
    overflow: "hidden",
  });

  const grip = document.createElement("span");
  grip.textContent = "⋮⋮";
  setStyles(grip, {
    fontSize: "11px",
    letterSpacing: "-1px",
    opacity: "0.75",
    flexShrink: "0",
  });

  const titleEl = document.createElement("span");
  titleEl.textContent = String(widgetTitle || "Widget");
  setStyles(titleEl, {
    fontWeight: "600",
    whiteSpace: "nowrap",
    overflow: "hidden",
    textOverflow: "ellipsis",
    opacity: "0.92",
  });

  dragZone.appendChild(grip);
  dragZone.appendChild(titleEl);
  dragZone.addEventListener("mousedown", (ev) => {
    if (ev.button !== 0 || widgetLocked) return;
    ev.preventDefault();
    send("widget_start_drag", {});
  });

  const actions = document.createElement("div");
  setStyles(actions, {
    display: "flex",
    alignItems: "center",
    gap: "3px",
    flexShrink: "0",
  });

  function makeIconBtn(label, text, onClick) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.title = label;
    btn.setAttribute("aria-label", label);
    btn.textContent = text;
    setStyles(btn, {
      display: "inline-flex",
      alignItems: "center",
      justifyContent: "center",
      width: "20px",
      height: "20px",
      borderRadius: "6px",
      border: "1px solid transparent",
      background: "transparent",
      color: "#faf5f0",
      fontSize: "11px",
      lineHeight: "1",
      cursor: "pointer",
      padding: "0",
      transition: "background 120ms ease, border-color 120ms ease",
    });
    btn.addEventListener("mouseenter", () => {
      btn.style.background = "rgba(255, 255, 255, 0.16)";
    });
    btn.addEventListener("mouseleave", () => {
      refreshButtons();
    });
    btn.addEventListener("mousedown", (ev) => ev.stopPropagation());
    btn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      onClick();
    });
    return btn;
  }

  const layerBtn = makeIconBtn("Toggle Always on Top / Desktop", "📌", () => {
    send("widget_toggle_layer", {});
  });
  const lockBtn = makeIconBtn("Lock / Unlock Position", "🔓", () => {
    send("widget_toggle_lock", {});
  });
  const aiBtn = makeIconBtn("Customize with AI Companion (Alt+K)", "✦", () => {
    send("ear_tab_clicked", {});
  });
  const hideBtn = makeIconBtn("Hide Widget", "✕", () => {
    send("widget_hide", {});
  });

  actions.appendChild(layerBtn);
  actions.appendChild(lockBtn);
  actions.appendChild(aiBtn);
  actions.appendChild(hideBtn);
  barWrap.appendChild(dragZone);
  barWrap.appendChild(actions);
  shadow.appendChild(barWrap);

  function refreshButtons() {
    const isTop = widgetLayer === "top";
    layerBtn.title = isTop ? "Pinned on top (click for desktop layer)" : "Desktop layer (click to pin on top)";
    layerBtn.style.background = isTop ? "rgba(184, 74, 39, 0.72)" : "transparent";
    layerBtn.style.borderColor = isTop ? "rgba(255, 255, 255, 0.35)" : "transparent";

    lockBtn.textContent = widgetLocked ? "🔒" : "🔓";
    lockBtn.title = widgetLocked ? "Position locked (click to unlock)" : "Unlock/Lock position";
    lockBtn.style.background = widgetLocked ? "rgba(255, 255, 255, 0.22)" : "transparent";
    lockBtn.style.borderColor = widgetLocked ? "rgba(255, 255, 255, 0.3)" : "transparent";

    aiBtn.style.background = "transparent";
    hideBtn.style.background = "transparent";
    dragZone.style.cursor = widgetLocked ? "default" : "grab";
    grip.style.opacity = widgetLocked ? "0.28" : "0.78";
  }
  refreshButtons();

  let barVisible = false;
  let hideTimer = null;
  function setBarVisible(next) {
    if (barVisible === next) return;
    barVisible = next;
    barWrap.style.opacity = next ? "1" : "0";
    barWrap.style.transform = next ? "translateY(0)" : "translateY(-4px)";
    barWrap.style.pointerEvents = next ? "auto" : "none";
  }

  document.addEventListener("mousemove", (ev) => {
    const inTopBand = ev.clientY <= 30;
    if (inTopBand) {
      if (hideTimer) {
        clearTimeout(hideTimer);
        hideTimer = null;
      }
      setBarVisible(true);
    } else if (barVisible && !hideTimer) {
      hideTimer = setTimeout(() => {
        hideTimer = null;
        setBarVisible(false);
      }, 220);
    }
  }, true);

  document.addEventListener("mouseleave", () => {
    if (hideTimer) {
      clearTimeout(hideTimer);
      hideTimer = null;
    }
    setBarVisible(false);
  });

  // Alt+K shortcut opens Companion AI for this widget
  window.addEventListener("keydown", (ev) => {
    if (ev.altKey && !ev.ctrlKey && !ev.metaKey && (ev.key === "k" || ev.key === "K")) {
      ev.preventDefault();
      send("ear_tab_clicked", {});
    }
  }, true);

  // Element pick mode (shared contract with Companion)
  let pickActive = false;
  const pickBox = document.createElement("div");
  setStyles(pickBox, {
    position: "fixed",
    display: "none",
    pointerEvents: "none",
    border: "2px solid #b84a27",
    background: "rgba(184, 74, 39, 0.14)",
    borderRadius: "4px",
    zIndex: "2147483647",
  });
  shadow.appendChild(pickBox);

  function buildSelector(el) {
    if (!el || el.nodeType !== 1) return "";
    if (el.id) return "#" + el.id;
    const parts = [];
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 5) {
      let seg = cur.tagName.toLowerCase();
      if (cur.classList && cur.classList.length > 0) {
        seg += "." + Array.from(cur.classList).slice(0, 2).join(".");
      }
      parts.unshift(seg);
      cur = cur.parentElement;
      depth++;
    }
    return parts.join(" > ");
  }

  function onPickMove(ev) {
    if (!pickActive) return;
    const el = document.elementFromPoint(ev.clientX, ev.clientY);
    if (!el || el === host) {
      pickBox.style.display = "none";
      return;
    }
    const r = el.getBoundingClientRect();
    setStyles(pickBox, {
      display: "block",
      left: r.left + "px",
      top: r.top + "px",
      width: r.width + "px",
      height: r.height + "px",
    });
  }

  function onPickClick(ev) {
    if (!pickActive) return;
    ev.preventDefault();
    ev.stopPropagation();
    const el = document.elementFromPoint(ev.clientX, ev.clientY);
    pickActive = false;
    pickBox.style.display = "none";
    document.removeEventListener("mousemove", onPickMove, true);
    document.removeEventListener("click", onPickClick, true);
    if (!el || el === host) return;
    const r = el.getBoundingClientRect();
    const cs = getComputed ? getComputed(el) : null;
    const computed_style = {};
    if (cs) {
      for (const k of ["color", "backgroundColor", "fontSize", "fontWeight", "padding", "borderRadius"]) {
        computed_style[k] = cs[k] || "";
      }
    }
    send("element_picked", {
      element: {
        selector: buildSelector(el),
        tag_name: el.tagName ? el.tagName.toLowerCase() : "div",
        text: truncate((el.innerText || el.textContent || "").trim(), MAX_TEXT_LEN),
        rect: { x: r.x, y: r.y, width: r.width, height: r.height },
        computed_style,
        framework_hint: null,
        page_url: sanitizeUrl(window.location.href),
      },
    });
  }

  function setPickMode(enabled) {
    pickActive = Boolean(enabled);
    if (pickActive) {
      document.addEventListener("mousemove", onPickMove, true);
      document.addEventListener("click", onPickClick, true);
    } else {
      pickBox.style.display = "none";
      document.removeEventListener("mousemove", onPickMove, true);
      document.removeEventListener("click", onPickClick, true);
    }
  }

  let flashTimer = null;
  function flashAttention() {
    if (flashTimer) clearTimeout(flashTimer);
    flashRing.style.opacity = "1";
    flashTimer = setTimeout(() => {
      flashRing.style.opacity = "0";
      flashTimer = null;
    }, 650);
  }

  Object.defineProperty(window, "__fictilWidgetCmd", {
    value: function (providedNonce, cmd) {
      if (providedNonce !== NONCE || !cmd || typeof cmd !== "object") return;
      switch (cmd.type) {
        case "set_state":
          if (cmd.layer === "desktop" || cmd.layer === "top") widgetLayer = cmd.layer;
          if (typeof cmd.locked === "boolean") widgetLocked = cmd.locked;
          if (typeof cmd.title === "string") {
            widgetTitle = cmd.title;
            titleEl.textContent = widgetTitle;
          }
          if (typeof cmd.opacity === "number") applyOpacity(cmd.opacity);
          refreshButtons();
          break;
        case "set_theme_tokens":
          applyThemeTokens(cmd.tokens);
          break;
        case "set_pick_mode":
          setPickMode(cmd.enabled);
          break;
        case "flash_attention":
          flashAttention();
          break;
      }
    },
    configurable: false,
    enumerable: false,
    writable: false,
  });

  function mount() {
    const parent = document.documentElement || document.body;
    if (parent && !host.isConnected) {
      parent.appendChild(host);
    }
    applyThemeTokens(initialTokens);
    applyOpacity(widgetOpacity);
  }

  if (document.documentElement) {
    mount();
  } else {
    document.addEventListener("DOMContentLoaded", mount, { once: true });
  }
})();
