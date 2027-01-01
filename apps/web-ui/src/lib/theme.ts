import { listen } from "@tauri-apps/api/event";
import {
  getThemeTokens,
  isDesktopRuntime,
  validateImportSource,
} from "./fictilApi";
import type {
  ImportValidationError,
  ThemeMode,
  ThemeTokenSource,
  ThemeTokensResponse,
  WallpaperThemeTokens,
} from "./fictilApi";

export type {
  ThemeMode,
  ThemeTokenSource,
  ThemeTokensResponse,
  WallpaperThemeTokens,
};

export interface ThemeStyleTarget {
  setProperty(name: string, value: string): void;
  removeProperty(name: string): void;
  setAttribute(name: string, value: string): void;
}

const DYNAMIC_CSS_VARS = [
  "--fictil-accent",
  "--fictil-accent-hover",
  "--fictil-accent-soft",
  "--fictil-accent-ink",
  "--fictil-glass-tint",
  "--fictil-border-tint",
] as const;

export const EVENT_THEME_UPDATED = "fictil://theme-updated";

export const DEFAULT_PILL_HOTKEY = "Alt+Shift+K";

export const PILL_HOTKEY_PRESETS = [
  "Alt+Shift+K",
  "Ctrl+Shift+K",
  "Alt+Space",
] as const;

export const MIN_BORDER_WIDTH_PX = 1;
export const DEFAULT_BORDER_WIDTH_PX = 2;
export const MAX_BORDER_WIDTH_PX = 8;

export function clampBorderWidthPx(raw: number): number {
  if (!Number.isFinite(raw)) {
    return DEFAULT_BORDER_WIDTH_PX;
  }
  return Math.min(
    MAX_BORDER_WIDTH_PX,
    Math.max(MIN_BORDER_WIDTH_PX, Math.round(raw)),
  );
}

export function parseBorderWidthInput(raw: string): number | null {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) {
    return null;
  }
  return clampBorderWidthPx(Number(trimmed));
}

function defaultDocumentTarget(): ThemeStyleTarget | null {
  if (typeof document === "undefined") {
    return null;
  }
  const root = document.documentElement;
  return {
    setProperty(name, value) {
      root.style.setProperty(name, value);
    },
    removeProperty(name) {
      root.style.removeProperty(name);
    },
    setAttribute(name, value) {
      root.setAttribute(name, value);
    },
  };
}

/**
 * Applies active theme tokens onto `:root` (or a lightweight target in Node tests).
 *
 * When `response.mode === "warm_clay"`, all dynamic inline overrides are forcibly
 * removed even if `response.tokens` contains fresh wallpaper-sampled colors.
 */
export function applyThemeToDocument(
  response: ThemeTokensResponse,
  isDark: boolean,
  target?: ThemeStyleTarget,
): void {
  const dest = target ?? defaultDocumentTarget();
  if (!dest) {
    return;
  }

  if (response.mode !== "wallpaper_dynamic") {
    for (const cssVar of DYNAMIC_CSS_VARS) {
      dest.removeProperty(cssVar);
    }
    dest.setAttribute("data-fictil-theme", "warm_clay");
    return;
  }

  const { tokens } = response;
  dest.setAttribute("data-fictil-theme", "wallpaper_dynamic");
  dest.setProperty(
    "--fictil-accent",
    isDark ? tokens.accentDark : tokens.accentLight,
  );
  dest.setProperty(
    "--fictil-accent-hover",
    isDark ? tokens.accentHoverDark : tokens.accentHoverLight,
  );
  dest.setProperty(
    "--fictil-accent-soft",
    isDark ? tokens.accentSoftDark : tokens.accentSoftLight,
  );
  dest.setProperty(
    "--fictil-accent-ink",
    isDark ? tokens.accentInkDark : tokens.accentInkLight,
  );
  dest.setProperty(
    "--fictil-glass-tint",
    isDark ? tokens.glassTintDark : tokens.glassTintLight,
  );
  dest.setProperty(
    "--fictil-border-tint",
    isDark ? tokens.borderTintDark : tokens.borderTintLight,
  );
}

export type OmniInputClassification =
  | { kind: "empty" }
  | { kind: "git_url"; value: string; error: ImportValidationError }
  | { kind: "local_path"; value: string; error: ImportValidationError }
  | { kind: "search"; value: string };

const WINDOWS_PATH_PREFIX_RE = /^(?:[A-Za-z]:[\\/]|\\\\)/;
const FORBIDDEN_GIT_HINT_RE = /(?:ext::|--upload-pack|--receive-pack|--exec)/i;

/**
 * Classifies text typed or pasted into the Pill Omni bar.
 *
 * Reuses `validateImportSource` so malicious Git flags, non-loopback HTTP URLs,
 * whitespace URLs, and invalid Windows paths fail inline before reaching IPC.
 */
export function classifyOmniInput(raw: string): OmniInputClassification {
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return { kind: "empty" };
  }

  if (
    trimmed.startsWith("-") ||
    trimmed.includes("://") ||
    trimmed.toLowerCase().startsWith("git@") ||
    FORBIDDEN_GIT_HINT_RE.test(trimmed)
  ) {
    return {
      kind: "git_url",
      value: trimmed,
      error: validateImportSource("git", trimmed),
    };
  }

  if (WINDOWS_PATH_PREFIX_RE.test(trimmed)) {
    return {
      kind: "local_path",
      value: trimmed,
      error: validateImportSource("local_dir", trimmed),
    };
  }

  return { kind: "search", value: trimmed };
}

export type PillHotkeyValidationError =
  | "empty"
  | "missing_modifier"
  | "duplicate_modifier"
  | "invalid_token"
  | null;

const MODIFIER_ALIASES: Record<string, string> = {
  alt: "alt",
  ctrl: "ctrl",
  control: "ctrl",
  shift: "shift",
  win: "win",
  windows: "win",
  meta: "win",
};

const CANONICAL_MODIFIER_ORDER = ["ctrl", "alt", "shift", "win"] as const;

const CANONICAL_MODIFIER_DISPLAY: Record<string, string> = {
  ctrl: "Ctrl",
  alt: "Alt",
  shift: "Shift",
  win: "Win",
};

const CANONICAL_NAMED_TRIGGER_KEYS: Record<string, string> = {
  space: "Space",
  tab: "Tab",
  enter: "Enter",
  return: "Enter",
  esc: "Esc",
  escape: "Esc",
  backspace: "Backspace",
  delete: "Delete",
  del: "Delete",
  insert: "Insert",
  ins: "Insert",
  home: "Home",
  end: "End",
  pageup: "PageUp",
  pgup: "PageUp",
  pagedown: "PageDown",
  pgdn: "PageDown",
  up: "Up",
  down: "Down",
  left: "Left",
  right: "Right",
  backquote: "`",
  grave: "`",
  tilde: "`",
  "`": "`",
  minus: "-",
  "-": "-",
  equal: "=",
  "=": "=",
  comma: ",",
  ",": ",",
  period: ".",
  ".": ".",
  slash: "/",
  "/": "/",
  backslash: "\\",
  "\\": "\\",
  semicolon: ";",
  ";": ";",
  quote: "'",
  "'": "'",
  bracketleft: "[",
  "[": "[",
  bracketright: "]",
  "]": "]",
};

function canonicalizeTriggerKey(lower: string): string | null {
  if (/^[a-z]$/.test(lower)) {
    return lower.toUpperCase();
  }
  if (/^[0-9]$/.test(lower)) {
    return lower;
  }
  if (/^f([1-9]|1[0-9]|2[0-4])$/.test(lower)) {
    return lower.toUpperCase();
  }
  return CANONICAL_NAMED_TRIGGER_KEYS[lower] ?? null;
}

function isValidTriggerKey(lower: string): boolean {
  return canonicalizeTriggerKey(lower) !== null;
}

/**
 * Mirrors `fictil-studio::pill::parse_hotkey` so invalid hotkey strings are caught
 * before saving settings.
 */
export function validatePillHotkeyInput(raw: string): PillHotkeyValidationError {
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return "empty";
  }

  const seenModifiers = new Set<string>();
  let hasTriggerKey = false;

  for (const rawPart of trimmed.split("+")) {
    const part = rawPart.trim();
    if (part.length === 0) {
      return "invalid_token";
    }
    const lower = part.toLowerCase();
    const canonicalMod = MODIFIER_ALIASES[lower];
    if (canonicalMod) {
      if (seenModifiers.has(canonicalMod)) {
        return "duplicate_modifier";
      }
      seenModifiers.add(canonicalMod);
      continue;
    }

    if (hasTriggerKey || !isValidTriggerKey(lower)) {
      return "invalid_token";
    }
    hasTriggerKey = true;
  }

  if (seenModifiers.size === 0) {
    return "missing_modifier";
  }
  if (!hasTriggerKey) {
    return "invalid_token";
  }

  return null;
}

/**
 * Normalizes a valid hotkey string into canonical modifier order and key casing
 * (e.g. `"shift + ctrl + k"` -> `"Ctrl+Shift+K"`). Invalid inputs return trimmed.
 */
export function normalizePillHotkeyInput(raw: string): string {
  const trimmed = raw.trim();
  if (validatePillHotkeyInput(trimmed) !== null) {
    return trimmed;
  }

  const seenModifiers = new Set<string>();
  let trigger = "";

  for (const rawPart of trimmed.split("+")) {
    const lower = rawPart.trim().toLowerCase();
    const canonicalMod = MODIFIER_ALIASES[lower];
    if (canonicalMod) {
      seenModifiers.add(canonicalMod);
    } else {
      trigger = canonicalizeTriggerKey(lower) ?? rawPart.trim();
    }
  }

  const orderedMods = CANONICAL_MODIFIER_ORDER.filter((m) =>
    seenModifiers.has(m),
  ).map((m) => CANONICAL_MODIFIER_DISPLAY[m]);

  return [...orderedMods, trigger].join("+");
}

export interface HotkeyKeyboardEventLike {
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
  code: string;
  key: string;
}

export type HotkeyCaptureResult =
  | { kind: "cancel" }
  | { kind: "modifiers_only"; modifiers: string[] }
  | { kind: "missing_modifier" }
  | { kind: "unsupported_key" }
  | { kind: "captured"; hotkey: string };

const LONE_MODIFIER_CODES = new Set([
  "ControlLeft",
  "ControlRight",
  "AltLeft",
  "AltRight",
  "ShiftLeft",
  "ShiftRight",
  "MetaLeft",
  "MetaRight",
  "OSLeft",
  "OSRight",
]);

const LONE_MODIFIER_KEYS = new Set([
  "Control",
  "Alt",
  "Shift",
  "Meta",
  "OS",
  "AltGraph",
]);

const CODE_TO_TRIGGER_KEY: Record<string, string> = {
  Space: "Space",
  Tab: "Tab",
  Enter: "Enter",
  Escape: "Esc",
  Backspace: "Backspace",
  Delete: "Delete",
  Insert: "Insert",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
  ArrowUp: "Up",
  ArrowDown: "Down",
  ArrowLeft: "Left",
  ArrowRight: "Right",
  Backquote: "`",
  Minus: "-",
  Equal: "=",
  Comma: ",",
  Period: ".",
  Slash: "/",
  Backslash: "\\",
  Semicolon: ";",
  Quote: "'",
  BracketLeft: "[",
  BracketRight: "]",
};

function mapKeyboardCodeToTriggerKey(code: string): string | null {
  if (/^Key[A-Z]$/.test(code)) {
    return code.slice(3);
  }
  if (/^Digit[0-9]$/.test(code)) {
    return code.slice(5);
  }
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) {
    return code;
  }
  return CODE_TO_TRIGGER_KEY[code] ?? null;
}

function mapFallbackKeyToTriggerKey(key: string): string | null {
  if (key === " ") {
    return "Space";
  }
  if (key.startsWith("Arrow")) {
    return canonicalizeTriggerKey(key.slice(5).toLowerCase());
  }
  return canonicalizeTriggerKey(key.toLowerCase());
}

/**
 * Converts a browser `KeyboardEvent` into a canonical Win32 hotkey string
 * compatible with `validatePillHotkeyInput` and `fictil-studio::pill::parse_hotkey`.
 */
export function formatHotkeyFromKeyboardEvent(
  event: HotkeyKeyboardEventLike,
): HotkeyCaptureResult {
  const modifiers: string[] = [];
  if (event.ctrlKey) modifiers.push("Ctrl");
  if (event.altKey) modifiers.push("Alt");
  if (event.shiftKey) modifiers.push("Shift");
  if (event.metaKey) modifiers.push("Win");

  const code = event.code || "";
  const key = event.key || "";

  if (LONE_MODIFIER_CODES.has(code) || LONE_MODIFIER_KEYS.has(key)) {
    return { kind: "modifiers_only", modifiers };
  }

  if ((code === "Escape" || key === "Escape") && modifiers.length === 0) {
    return { kind: "cancel" };
  }

  const trigger = code
    ? mapKeyboardCodeToTriggerKey(code)
    : mapFallbackKeyToTriggerKey(key);

  if (!trigger) {
    return { kind: "unsupported_key" };
  }
  if (modifiers.length === 0) {
    return { kind: "missing_modifier" };
  }

  return {
    kind: "captured",
    hotkey: [...modifiers, trigger].join("+"),
  };
}

export interface ThemeSubscriptionDeps {
  fetchTokens: () => Promise<ThemeTokensResponse>;
  listenThemeUpdated: (
    handler: (payload: ThemeTokensResponse) => void,
  ) => Promise<() => void>;
  isDark?: () => boolean;
  watchColorScheme?: (onChange: () => void) => () => void;
  target?: ThemeStyleTarget;
  onUpdate?: (res: ThemeTokensResponse) => void;
}

/**
 * Starts a theme subscription that ignores the initial `fetchTokens()` result if a
 * newer `fictil://theme-updated` event arrived before the fetch resolved.
 */
export function startThemeSubscription(deps: ThemeSubscriptionDeps): () => void {
  let active = true;
  let receivedEvent = false;
  let latest: ThemeTokensResponse | null = null;
  let unlisten: (() => void) | null = null;

  const applyLatest = (res: ThemeTokensResponse | null) => {
    if (!active || !res) {
      return;
    }
    applyThemeToDocument(res, Boolean(deps.isDark?.()), deps.target);
  };

  const handleThemePayload = (res: ThemeTokensResponse) => {
    if (!active) {
      return;
    }
    latest = res;
    applyLatest(res);
    deps.onUpdate?.(res);
  };

  const unwatchScheme = deps.watchColorScheme?.(() => {
    applyLatest(latest);
  });

  void deps
    .listenThemeUpdated((payload) => {
      if (!active) {
        return;
      }
      receivedEvent = true;
      handleThemePayload(payload);
    })
    .then((fn) => {
      if (!active) {
        fn();
      } else {
        unlisten = fn;
      }
    })
    .catch(() => {});

  void deps
    .fetchTokens()
    .then((res) => {
      if (!active || receivedEvent) {
        return;
      }
      handleThemePayload(res);
    })
    .catch(() => {
      // Keep default warm clay CSS tokens until daemon is ready.
    });

  return () => {
    active = false;
    unlisten?.();
    unwatchScheme?.();
  };
}

/**
 * Fetches active theme tokens, listens to `fictil://theme-updated`, and re-applies
 * tokens whenever the OS `prefers-color-scheme` media query changes.
 */
export function subscribeDesktopTheme(
  onUpdate?: (res: ThemeTokensResponse) => void,
): () => void {
  if (!isDesktopRuntime() || typeof window === "undefined") {
    return () => {};
  }

  const media =
    typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-color-scheme: dark)")
      : null;

  return startThemeSubscription({
    fetchTokens: () => getThemeTokens(),
    listenThemeUpdated: (handler) =>
      listen<ThemeTokensResponse>(EVENT_THEME_UPDATED, (event) => {
        if (event.payload) {
          handler(event.payload);
        }
      }),
    isDark: () => Boolean(media?.matches),
    watchColorScheme: media
      ? (onChange) => {
          if (typeof media.addEventListener === "function") {
            media.addEventListener("change", onChange);
            return () => media.removeEventListener("change", onChange);
          }
          if (typeof media.addListener === "function") {
            media.addListener(onChange);
            return () => media.removeListener(onChange);
          }
          return () => {};
        }
      : undefined,
    onUpdate,
  });
}
