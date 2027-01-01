(() => {
  if (window !== window.top) return;
  if (Object.prototype.hasOwnProperty.call(window, "__fictilApplyCmd")) return;

  const NONCE = "__FICTIL_NONCE__";
  const MAX_BORDER_WIDTH = Math.max(1, Number("__FICTIL_MAX_BORDER_WIDTH__") || 8);
  let borderVisible = __FICTIL_BORDER_VISIBLE__;
  let borderWidth = Math.max(1, Math.min(MAX_BORDER_WIDTH, Number("__FICTIL_BORDER_WIDTH__") || 2));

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
  const origXhrOpen = window.XMLHttpRequest
    ? window.XMLHttpRequest.prototype.open
    : null;
  const origXhrSend = window.XMLHttpRequest
    ? window.XMLHttpRequest.prototype.send
    : null;
  const getComputed =
    typeof window.getComputedStyle === "function"
      ? window.getComputedStyle.bind(window)
      : null;
  const xhrMeta = typeof WeakMap === "function" ? new WeakMap() : null;

  function truncate(value, max) {
    const str = value == null ? "" : String(value);
    return str.length > max ? str.slice(0, max) : str;
  }

  function sanitizeKvPairs(raw, prefix) {
    if (!raw || raw.length < 2) return "";
    const parts = raw.slice(1).split("&");
    for (let i = 0; i < parts.length; i++) {
      const eq = parts[i].indexOf("=");
      if (eq <= 0) continue;
      const rawKey = parts[i].slice(0, eq);
      let decoded = rawKey;
      try {
        decoded = decodeURIComponent(rawKey);
      } catch (_) {}
      if (SENSITIVE_PARAM_RE.test(decoded)) {
        parts[i] = rawKey + "=[REDACTED]";
      }
    }
    return prefix + parts.join("&");
  }

  function sanitizeUrl(raw) {
    if (raw == null || raw === "") return "";
    const input = String(raw);
    try {
      const u = new URL(input, window.location.href);
      u.username = "";
      u.password = "";
      const query = sanitizeKvPairs(u.search, "?");
      const hash =
        u.hash && u.hash.indexOf("=") >= 0
          ? sanitizeKvPairs(u.hash, "#")
          : u.hash;
      const base =
        u.origin && u.origin !== "null"
          ? u.origin + u.pathname
          : u.protocol + u.pathname;
      return truncate(base + query + hash, MAX_MSG_LEN);
    } catch (_) {
      let cleaned = input.replace(URL_USERINFO_RE, "$1");
      const hashIdx = cleaned.indexOf("#");
      let hash = "";
      if (hashIdx >= 0) {
        const rawHash = cleaned.slice(hashIdx);
        cleaned = cleaned.slice(0, hashIdx);
        hash = rawHash.indexOf("=") >= 0 ? sanitizeKvPairs(rawHash, "#") : rawHash;
      }
      const qIdx = cleaned.indexOf("?");
      if (qIdx >= 0) {
        cleaned =
          cleaned.slice(0, qIdx) + sanitizeKvPairs(cleaned.slice(qIdx), "?");
      }
      return truncate(cleaned + hash, MAX_MSG_LEN);
    }
  }

  function cloneNullProto(src) {
    if (src == null || typeof src !== "object") return src;
    if (isArray(src)) {
      const arr = [];
      for (let i = 0; i < src.length; i++) {
        arr[i] = cloneNullProto(src[i]);
      }
      return arr;
    }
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
      payload.__fictil_bridge = true;
      payload.nonce = NONCE;
      payload.type = type;
      postMsg(jsonStringify(payload));
    } catch (_) {}
  }

  function setStyles(el, styles) {
    const keys = objKeys(styles);
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      el.style[key] = styles[key];
    }
  }

  function cssEscape(value) {
    if (window.CSS && typeof window.CSS.escape === "function") {
      return window.CSS.escape(value);
    }
    return String(value).replace(/[^a-zA-Z0-9_-]/g, "\\$&");
  }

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

  function formatArgs(args) {
    const out = [];
    for (let i = 0; i < args.length; i++) {
      const item = args[i];
      if (item && typeof item === "object" && typeof item.message === "string") {
        out.push(item.message);
      } else if (typeof item === "string") {
        out.push(item);
      } else {
        try {
          out.push(jsonStringify(item));
        } catch (_) {
          out.push(String(item));
        }
      }
    }
    return out.join(" ");
  }

  // Create isolated Shadow DOM UI using CSSOM writes only (zero <style> tags / style attrs).
  const host = document.createElement("div");
  host.id = "__fictil_host__";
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
    border: "0",
  });

  const shadow = host.attachShadow({ mode: "closed" });

  const borderEl = document.createElement("div");
  setStyles(borderEl, {
    position: "fixed",
    top: "0",
    right: "0",
    bottom: "0",
    left: "0",
    boxSizing: "border-box",
    pointerEvents: "none",
    zIndex: "2147483646",
    borderStyle: "solid",
    borderColor: "#b84a27",
  });

  const earTab = document.createElement("button");
  earTab.type = "button";
  earTab.textContent = "软陶 / Fictil";
  setStyles(earTab, {
    position: "fixed",
    right: "0",
    top: "50%",
    transform: "translateY(-50%)",
    pointerEvents: "auto",
    zIndex: "2147483647",
    backgroundColor: "#b84a27",
    color: "#fff8f3",
    border: "0",
    borderTopLeftRadius: "8px",
    borderBottomLeftRadius: "8px",
    padding: "8px 7px",
    fontFamily: "system-ui, -apple-system, 'Segoe UI', sans-serif",
    fontSize: "12px",
    fontWeight: "600",
    lineHeight: "1.2",
    cursor: "pointer",
    opacity: "0.86",
    boxShadow: "0 2px 8px rgba(0, 0, 0, 0.24)",
    transition: "padding 120ms ease, opacity 120ms ease",
  });
  earTab.addEventListener("mouseenter", () => {
    earTab.style.opacity = "1";
    earTab.style.padding = "8px 12px";
  });
  earTab.addEventListener("mouseleave", () => {
    earTab.style.opacity = "0.86";
    earTab.style.padding = "8px 7px";
  });
  earTab.addEventListener("click", (e) => {
    e.preventDefault();
    e.stopPropagation();
    send("ear_tab_clicked", {});
  });

  const highlightBox = document.createElement("div");
  setStyles(highlightBox, {
    position: "fixed",
    display: "none",
    pointerEvents: "none",
    zIndex: "2147483646",
    boxSizing: "border-box",
    border: "2px solid #b84a27",
    backgroundColor: "rgba(184, 74, 39, 0.14)",
    borderRadius: "3px",
  });

  const pickBanner = document.createElement("div");
  pickBanner.textContent = "点选元素发送给软陶 · Esc 退出 / Pick element · Esc to cancel";
  setStyles(pickBanner, {
    position: "fixed",
    top: "10px",
    left: "50%",
    transform: "translateX(-50%)",
    display: "none",
    pointerEvents: "none",
    zIndex: "2147483647",
    backgroundColor: "#231a16",
    color: "#fff8f3",
    border: "1px solid #b84a27",
    borderRadius: "999px",
    padding: "6px 14px",
    fontFamily: "system-ui, -apple-system, 'Segoe UI', sans-serif",
    fontSize: "12px",
    fontWeight: "500",
    boxShadow: "0 4px 14px rgba(0, 0, 0, 0.28)",
  });

  const downloadTray = document.createElement("div");
  setStyles(downloadTray, {
    position: "fixed",
    right: "16px",
    bottom: "16px",
    display: "flex",
    flexDirection: "column",
    gap: "8px",
    width: "320px",
    maxWidth: "calc(100vw - 32px)",
    pointerEvents: "none",
    zIndex: "2147483647",
    fontFamily: "system-ui, -apple-system, 'Segoe UI', sans-serif",
  });

  shadow.appendChild(borderEl);
  shadow.appendChild(highlightBox);
  shadow.appendChild(pickBanner);
  shadow.appendChild(earTab);
  shadow.appendChild(downloadTray);

  const downloadToasts = objCreate(null);
  const downloadOrder = [];

  function formatBytes(n) {
    if (typeof n !== "number" || !isFinite(n) || n < 0) return "";
    if (n < 1024) return n + " B";
    if (n < 1024 * 1024) return (n / 1024).toFixed(1) + " KB";
    return (n / (1024 * 1024)).toFixed(2) + " MB";
  }

  function removeDownloadToast(id) {
    const entry = downloadToasts[id];
    if (!entry) return;
    if (entry.timer) {
      clearTimeout(entry.timer);
      entry.timer = null;
    }
    if (entry.el && entry.el.parentNode) {
      entry.el.parentNode.removeChild(entry.el);
    }
    delete downloadToasts[id];
    const idx = downloadOrder.indexOf(id);
    if (idx >= 0) downloadOrder.splice(idx, 1);
  }

  function scheduleToastDismiss(entry, ms) {
    if (entry.timer) clearTimeout(entry.timer);
    if (entry.hovered) return;
    entry.timer = setTimeout(() => {
      removeDownloadToast(entry.id);
    }, ms);
  }

  function upsertDownloadToast(info) {
    if (!info || typeof info.id !== "string" || !info.id) return;
    ensureMounted();
    let entry = downloadToasts[info.id];
    if (!entry) {
      while (downloadOrder.length >= 3) {
        removeDownloadToast(downloadOrder[0]);
      }
      const card = document.createElement("div");
      setStyles(card, {
        pointerEvents: "auto",
        backgroundColor: "rgba(255, 255, 255, 0.94)",
        backdropFilter: "blur(14px)",
        webkitBackdropFilter: "blur(14px)",
        color: "#1b1d22",
        border: "1px solid rgba(27, 29, 34, 0.14)",
        borderRadius: "14px",
        padding: "11px 13px",
        boxShadow: "0 10px 28px rgba(0, 0, 0, 0.16)",
        display: "flex",
        flexDirection: "column",
        gap: "6px",
        fontSize: "12px",
        lineHeight: "1.35",
      });

      const header = document.createElement("div");
      setStyles(header, {
        display: "flex",
        alignItems: "center",
        justifyContent: "space-between",
        gap: "8px",
      });

      const badge = document.createElement("span");
      setStyles(badge, {
        fontSize: "11px",
        fontWeight: "600",
        padding: "2px 8px",
        borderRadius: "999px",
        backgroundColor: "rgba(37, 99, 235, 0.12)",
        color: "#1d4ed8",
        whiteSpace: "nowrap",
      });

      const closeBtn = document.createElement("button");
      closeBtn.type = "button";
      closeBtn.textContent = "×";
      closeBtn.setAttribute("aria-label", "Close");
      setStyles(closeBtn, {
        border: "0",
        backgroundColor: "transparent",
        color: "#6b7280",
        fontSize: "15px",
        lineHeight: "1",
        cursor: "pointer",
        padding: "2px 5px",
        borderRadius: "6px",
      });

      header.appendChild(badge);
      header.appendChild(closeBtn);

      const fileNameEl = document.createElement("div");
      setStyles(fileNameEl, {
        fontWeight: "600",
        color: "#111827",
        overflow: "hidden",
        textOverflow: "ellipsis",
        whiteSpace: "nowrap",
      });

      const folderEl = document.createElement("div");
      setStyles(folderEl, {
        fontSize: "11px",
        color: "#6b7280",
        overflow: "hidden",
        textOverflow: "ellipsis",
        whiteSpace: "nowrap",
      });

      const progressTrack = document.createElement("div");
      setStyles(progressTrack, {
        height: "4px",
        borderRadius: "999px",
        backgroundColor: "rgba(27, 29, 34, 0.08)",
        overflow: "hidden",
      });

      const progressBar = document.createElement("div");
      setStyles(progressBar, {
        height: "100%",
        width: "18%",
        borderRadius: "999px",
        backgroundColor: "#2563eb",
        transition: "width 140ms ease",
      });
      progressTrack.appendChild(progressBar);

      const footer = document.createElement("div");
      setStyles(footer, {
        display: "none",
        alignItems: "center",
        justifyContent: "flex-end",
        gap: "8px",
        marginTop: "2px",
      });

      const revealBtn = document.createElement("button");
      revealBtn.type = "button";
      revealBtn.textContent = "打开所在文件夹 / Open Folder";
      setStyles(revealBtn, {
        border: "1px solid rgba(37, 99, 235, 0.25)",
        backgroundColor: "rgba(37, 99, 235, 0.1)",
        color: "#1d4ed8",
        fontSize: "11px",
        fontWeight: "600",
        padding: "4px 10px",
        borderRadius: "8px",
        cursor: "pointer",
      });
      footer.appendChild(revealBtn);

      card.appendChild(header);
      card.appendChild(fileNameEl);
      card.appendChild(folderEl);
      card.appendChild(progressTrack);
      card.appendChild(footer);

      entry = {
        id: info.id,
        el: card,
        badge,
        fileNameEl,
        folderEl,
        progressTrack,
        progressBar,
        footer,
        timer: null,
        hovered: false,
        terminal: false,
      };
      closeBtn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        removeDownloadToast(info.id);
      });
      revealBtn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        send("reveal_download", { download_id: info.id });
      });
      card.addEventListener("mouseenter", () => {
        entry.hovered = true;
        if (entry.timer) {
          clearTimeout(entry.timer);
          entry.timer = null;
        }
      });
      card.addEventListener("mouseleave", () => {
        entry.hovered = false;
        if (entry.terminal) {
          scheduleToastDismiss(entry, 5000);
        }
      });

      downloadToasts[info.id] = entry;
      downloadOrder.push(info.id);
      downloadTray.appendChild(card);
    }

    entry.fileNameEl.textContent = truncate(info.file_name || "download", 120);
    entry.fileNameEl.title = info.file_name || "";
    entry.folderEl.textContent = info.folder_label
      ? "保存到: " + truncate(info.folder_label, 140)
      : "";
    entry.folderEl.title = info.folder_label || "";

    const recv = typeof info.bytes_received === "number" ? info.bytes_received : 0;
    const total = typeof info.total_bytes === "number" && info.total_bytes > 0 ? info.total_bytes : 0;

    if (info.state === "completed") {
      entry.terminal = true;
      const sizeStr = recv > 0 ? " · " + formatBytes(recv) : "";
      entry.badge.textContent = "下载完成" + sizeStr;
      entry.badge.style.backgroundColor = "rgba(22, 163, 74, 0.14)";
      entry.badge.style.color = "#15803d";
      entry.progressTrack.style.display = "none";
      entry.footer.style.display = "flex";
      scheduleToastDismiss(entry, 9000);
    } else if (info.state === "interrupted") {
      entry.terminal = true;
      entry.badge.textContent = "下载已中断";
      entry.badge.style.backgroundColor = "rgba(220, 38, 38, 0.12)";
      entry.badge.style.color = "#b91c1c";
      entry.progressTrack.style.display = "none";
      entry.footer.style.display = "none";
      scheduleToastDismiss(entry, 7000);
    } else {
      entry.terminal = false;
      if (total > 0) {
        const pct = Math.max(2, Math.min(100, Math.round((recv / total) * 100)));
        entry.badge.textContent = "下载中 · " + pct + "%";
        entry.progressBar.style.width = pct + "%";
      } else if (recv > 0) {
        entry.badge.textContent = "下载中 · " + formatBytes(recv);
        entry.progressBar.style.width = "45%";
      } else {
        entry.badge.textContent = "正在准备下载…";
        entry.progressBar.style.width = "15%";
      }
      entry.badge.style.backgroundColor = "rgba(37, 99, 235, 0.12)";
      entry.badge.style.color = "#1d4ed8";
      entry.progressTrack.style.display = "block";
      entry.footer.style.display = "none";
    }
  }

  let mounted = false;
  function ensureMounted() {
    if (!document.documentElement) return;
    if (!mounted || !host.isConnected) {
      mounted = true;
      document.documentElement.appendChild(host);
    }
  }

  function applyBorder() {
    borderEl.style.display = borderVisible ? "block" : "none";
    borderEl.style.borderWidth = borderWidth + "px";
  }

  applyBorder();
  ensureMounted();
  if (!mounted) {
    document.addEventListener("DOMContentLoaded", ensureMounted, { once: true });
  }

  // Element picker logic.
  let pickActive = false;

  function computeSelector(el) {
    if (el.id) {
      return "#" + cssEscape(el.id);
    }
    const parts = [];
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 5) {
      const tag = cur.tagName.toLowerCase();
      if (tag === "html") break;
      if (cur.id) {
        parts.unshift("#" + cssEscape(cur.id));
        break;
      }
      let segment = tag;
      if (cur.classList && cur.classList.length > 0) {
        const clsLimit = Math.min(cur.classList.length, 2);
        for (let i = 0; i < clsLimit; i++) {
          segment += "." + cssEscape(cur.classList[i]);
        }
      }
      const parent = cur.parentElement;
      if (parent) {
        let sameTag = 0;
        let idx = 0;
        for (let i = 0; i < parent.children.length; i++) {
          const sib = parent.children[i];
          if (sib.tagName === cur.tagName) {
            sameTag++;
            if (sib === cur) idx = sameTag;
          }
        }
        if (sameTag > 1 && idx > 0) {
          segment += ":nth-of-type(" + idx + ")";
        }
      }
      parts.unshift(segment);
      if (tag === "body") break;
      cur = parent;
      depth++;
    }
    return parts.join(" > ") || el.tagName.toLowerCase();
  }

  function extractFrameworkHint(el) {
    let cur = el;
    for (let depth = 0; cur && depth < 5; depth++, cur = cur.parentElement) {
      const keys = objKeys(cur);
      for (let i = 0; i < keys.length; i++) {
        const k = keys[i];
        if (
          k.indexOf("__reactFiber$") === 0 ||
          k.indexOf("__reactInternalInstance$") === 0
        ) {
          const fiber = cur[k];
          const type = fiber && (fiber.type || fiber.elementType);
          const name =
            (type && (type.displayName || type.name)) ||
            (fiber &&
              fiber.return &&
              fiber.return.type &&
              (fiber.return.type.displayName || fiber.return.type.name));
          if (typeof name === "string" && name) return "react:" + name;
          return "react";
        }
        if (k.indexOf("__reactProps$") === 0) {
          return "react";
        }
      }
      if (cur.__vueParentComponent) {
        const comp = cur.__vueParentComponent;
        const name = comp.type && (comp.type.name || comp.type.__name);
        return typeof name === "string" && name ? "vue:" + name : "vue";
      }
      if (cur.__vue__ && cur.__vue__.$options) {
        const name = cur.__vue__.$options.name;
        return typeof name === "string" && name ? "vue:" + name : "vue";
      }
    }
    return null;
  }

  function extractComputedStyle(el) {
    const out = {};
    if (!getComputed) return out;
    const cs = getComputed(el);
    const props = [
      "color",
      "background-color",
      "font-size",
      "font-weight",
      "font-family",
      "display",
      "position",
      "padding",
      "margin",
      "border-radius",
      "width",
      "height",
    ];
    for (let i = 0; i < props.length; i++) {
      const prop = props[i];
      const val = cs.getPropertyValue(prop);
      if (val) out[prop] = val;
    }
    return out;
  }

  function resolveTargetElement(rawTarget) {
    if (!rawTarget) return null;
    if (rawTarget === host) return null;
    if (rawTarget.nodeType === 1) return rawTarget;
    return rawTarget.parentElement || null;
  }

  function onPickMouseMove(e) {
    if (!pickActive) return;
    const el = resolveTargetElement(e.target);
    if (!el) {
      highlightBox.style.display = "none";
      return;
    }
    const r = el.getBoundingClientRect();
    highlightBox.style.display = "block";
    highlightBox.style.left = r.left + "px";
    highlightBox.style.top = r.top + "px";
    highlightBox.style.width = r.width + "px";
    highlightBox.style.height = r.height + "px";
  }

  function onPickClick(e) {
    if (!pickActive) return;
    const el = resolveTargetElement(e.target);
    if (!el) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    e.stopPropagation();

    setPickMode(false);
    const r = el.getBoundingClientRect();
    const rawText = (el.innerText || el.textContent || "")
      .replace(/\s+/g, " ")
      .trim();
    send("element_picked", {
      element: {
        selector: computeSelector(el),
        tag_name: el.tagName.toLowerCase(),
        text: truncate(rawText, MAX_TEXT_LEN),
        rect: { x: r.x, y: r.y, width: r.width, height: r.height },
        computed_style: extractComputedStyle(el),
        framework_hint: extractFrameworkHint(el),
        page_url: sanitizeUrl(window.location.href),
      },
    });
  }

  function onPickKeyDown(e) {
    if (!pickActive) return;
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      setPickMode(false);
    }
  }

  function setPickMode(enabled) {
    ensureMounted();
    const next = Boolean(enabled);
    if (next === pickActive) return;
    pickActive = next;
    pickBanner.style.display = pickActive ? "block" : "none";
    highlightBox.style.display = "none";
    if (pickActive) {
      window.addEventListener("mousemove", onPickMouseMove, true);
      window.addEventListener("click", onPickClick, true);
      window.addEventListener("keydown", onPickKeyDown, true);
    } else {
      window.removeEventListener("mousemove", onPickMouseMove, true);
      window.removeEventListener("click", onPickClick, true);
      window.removeEventListener("keydown", onPickKeyDown, true);
    }
  }

  // Host-controlled command hook gated by closure-local nonce.
  Object.defineProperty(window, "__fictilApplyCmd", {
    value: function (nonce, cmd) {
      if (nonce !== NONCE || !cmd || typeof cmd !== "object") return false;
      if (cmd.type === "set_pick_mode") {
        setPickMode(cmd.enabled);
        return true;
      }
      if (cmd.type === "set_border_style") {
        borderVisible = Boolean(cmd.visible);
        borderWidth = Math.max(1, Math.min(MAX_BORDER_WIDTH, Number(cmd.width_px) || borderWidth));
        ensureMounted();
        applyBorder();
        return true;
      }
      if (cmd.type === "download_update") {
        upsertDownloadToast(cmd.download);
        return true;
      }
      return false;
    },
    writable: false,
    configurable: false,
    enumerable: false,
  });

  // Global Alt+K companion shortcut.
  window.addEventListener(
    "keydown",
    (e) => {
      if (
        e.altKey &&
        !e.ctrlKey &&
        !e.metaKey &&
        typeof e.key === "string" &&
        e.key.toLowerCase() === "k"
      ) {
        e.preventDefault();
        e.stopPropagation();
        send("ear_tab_clicked", {});
      }
    },
    true
  );

  // Error interceptors (truncated to 1024 chars, URLs sanitized, never read headers/body).
  if (origConsoleError) {
    console.error = function (...args) {
      reportError("console_error", formatArgs(args), window.location.href, null);
      return origConsoleError.apply(console, args);
    };
  }

  window.addEventListener(
    "error",
    (e) => {
      if (e && e.message) {
        reportError("runtime_error", e.message, e.filename || window.location.href, null);
      } else if (e && e.target && (e.target.src || e.target.href)) {
        const resUrl = e.target.src || e.target.href;
        reportError(
          "runtime_error",
          "Resource failed to load: " + sanitizeUrl(resUrl),
          resUrl,
          null
        );
      }
    },
    true
  );

  window.addEventListener("unhandledrejection", (e) => {
    const reason = e ? e.reason : "Unhandled promise rejection";
    const msg =
      reason && typeof reason === "object" && typeof reason.message === "string"
        ? reason.message
        : String(reason);
    reportError("unhandled_rejection", msg, window.location.href, null);
  });

  if (origFetch) {
    window.fetch = function (input, init) {
      const rawUrl =
        typeof input === "string"
          ? input
          : input && typeof input.url === "string"
          ? input.url
          : String(input);
      const safeUrl = sanitizeUrl(rawUrl);
      return origFetch(input, init).then(
        (res) => {
          if (res && res.status >= 400) {
            reportError(
              "network_error",
              "HTTP " + res.status + (res.statusText ? " " + res.statusText : "") + " " + safeUrl,
              rawUrl,
              res.status
            );
          }
          return res;
        },
        (err) => {
          const msg =
            err && typeof err.message === "string" ? err.message : String(err);
          reportError("network_error", msg + " " + safeUrl, rawUrl, null);
          throw err;
        }
      );
    };
  }

  if (origXhrOpen && origXhrSend && xhrMeta) {
    window.XMLHttpRequest.prototype.open = function (method, url) {
      const rawUrl = url == null ? "" : String(url);
      let meta = xhrMeta.get(this);
      if (!meta) {
        meta = { url: rawUrl, bound: false, networkError: false };
        xhrMeta.set(this, meta);
      } else {
        meta.url = rawUrl;
        meta.networkError = false;
      }
      return origXhrOpen.apply(this, arguments);
    };

    window.XMLHttpRequest.prototype.send = function () {
      const meta = xhrMeta.get(this);
      if (meta && !meta.bound) {
        meta.bound = true;
        this.addEventListener("error", () => {
          meta.networkError = true;
        });
        this.addEventListener("loadend", () => {
          const safeUrl = sanitizeUrl(meta.url);
          if (this.status >= 400) {
            reportError(
              "network_error",
              "HTTP " + this.status + " " + safeUrl,
              meta.url,
              this.status
            );
          } else if (this.status === 0 && meta.networkError) {
            reportError("network_error", "XHR network error " + safeUrl, meta.url, null);
          }
        });
      }
      return origXhrSend.apply(this, arguments);
    };
  }
})();
