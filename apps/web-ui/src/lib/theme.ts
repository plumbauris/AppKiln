import { listen } from "@tauri-apps/api/event";
import {
  getThemeTokens,
  isDesktopRuntime,
  validateImportSource,
} from "./kilnApi";
import type {
  ImportValidationError,
  ThemeMode,
  ThemeTokenSource,
  ThemeTokensResponse,
  WallpaperThemeTokens,
} from "./kilnApi";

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
  "--kiln-accent",
  "--kiln-accent-hover",
  "--kiln-accent-soft",
  "--kiln-accent-ink",
  "--kiln-glass-tint",
  "--kiln-border-tint",
] as const;

export const EVENT_THEME_UPDATED = "kiln://theme-updated";

export const PILL_HOTKEY_PRESETS = [
  "Alt+Shift+K",
  "Ctrl+Shift+K",
  "Alt+Space",
] as const;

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
    dest.setAttribute("data-kiln-theme", "warm_clay");
    return;
  }

  const { tokens } = response;
  dest.setAttribute("data-kiln-theme", "wallpaper_dynamic");
  dest.setProperty(
    "--kiln-accent",
    isDark ? tokens.accentDark : tokens.accentLight,
  );
  dest.setProperty(
    "--kiln-accent-hover",
    isDark ? tokens.accentHoverDark : tokens.accentHoverLight,
  );
  dest.setProperty(
    "--kiln-accent-soft",
    isDark ? tokens.accentSoftDark : tokens.accentSoftLight,
  );
  dest.setProperty(
    "--kiln-accent-ink",
    isDark ? tokens.accentInkDark : tokens.accentInkLight,
  );
  dest.setProperty(
    "--kiln-glass-tint",
    isDark ? tokens.glassTintDark : tokens.glassTintLight,
  );
  dest.setProperty(
    "--kiln-border-tint",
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

const NAMED_TRIGGER_KEYS = new Set([
  "space",
  "tab",
  "enter",
  "return",
  "esc",
  "escape",
  "backspace",
  "delete",
  "del",
  "insert",
  "ins",
  "home",
  "end",
  "pageup",
  "pgup",
  "pagedown",
  "pgdn",
  "up",
  "down",
  "left",
  "right",
  "backquote",
  "grave",
  "tilde",
  "`",
  "minus",
  "-",
  "equal",
  "=",
  "comma",
  ",",
  "period",
  ".",
  "slash",
  "/",
  "backslash",
  "\\",
  "semicolon",
  ";",
  "quote",
  "'",
  "bracketleft",
  "[",
  "bracketright",
  "]",
]);

function isValidTriggerKey(lower: string): boolean {
  if (/^[a-z0-9]$/.test(lower)) {
    return true;
  }
  if (/^f([1-9]|1[0-9]|2[0-4])$/.test(lower)) {
    return true;
  }
  return NAMED_TRIGGER_KEYS.has(lower);
}

/**
 * Mirrors `appkiln-studio::pill::parse_hotkey` so invalid hotkey strings are caught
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
 * newer `kiln://theme-updated` event arrived before the fetch resolved.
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
 * Fetches active theme tokens, listens to `kiln://theme-updated`, and re-applies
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
