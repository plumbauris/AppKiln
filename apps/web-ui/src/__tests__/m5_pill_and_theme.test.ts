import { describe, expect, it } from "vitest";
import en from "../i18n/locales/en.json";
import zhCN from "../i18n/locales/zh-CN.json";
import {
  PILL_HOTKEY_PRESETS,
  applyThemeToDocument,
  classifyOmniInput,
  startThemeSubscription,
  validatePillHotkeyInput,
} from "../lib/theme";
import type {
  ThemeStyleTarget,
  ThemeTokensResponse,
  WallpaperThemeTokens,
} from "../lib/theme";

function collectLeafEntries(
  obj: Record<string, unknown>,
  prefix = "",
): Array<[string, unknown]> {
  return Object.entries(obj).flatMap(([k, v]) => {
    const key = prefix ? `${prefix}.${k}` : k;
    return v && typeof v === "object" && !Array.isArray(v)
      ? collectLeafEntries(v as Record<string, unknown>, key)
      : [[key, v]];
  });
}

function makeFakeTarget(): {
  target: ThemeStyleTarget;
  props: Map<string, string>;
  attrs: Map<string, string>;
} {
  const props = new Map<string, string>();
  const attrs = new Map<string, string>();
  return {
    props,
    attrs,
    target: {
      setProperty(name, value) {
        props.set(name, value);
      },
      removeProperty(name) {
        props.delete(name);
      },
      setAttribute(name, value) {
        attrs.set(name, value);
      },
    },
  };
}

const SAMPLE_WALLPAPER_TOKENS: WallpaperThemeTokens = {
  source: "wallpaper",
  accentLight: "#1f5e7a",
  accentDark: "#7fd0f2",
  accentHoverLight: "#164b63",
  accentHoverDark: "#9be0fc",
  accentSoftLight: "#e3eef2",
  accentSoftDark: "#1d323b",
  accentInkLight: "#ffffff",
  accentInkDark: "#1b120d",
  glassTintLight: "rgba(230, 238, 240, 0.72)",
  glassTintDark: "rgba(32, 42, 46, 0.74)",
  borderTintLight: "#557d8f",
  borderTintDark: "#7ea9bc",
  sampledRgb: [34, 139, 178],
};

describe("classifyOmniInput", () => {
  it("classifies empty and whitespace-only strings as empty", () => {
    expect(classifyOmniInput("")).toEqual({ kind: "empty" });
    expect(classifyOmniInput("   \t\n  ")).toEqual({ kind: "empty" });
  });

  it("classifies valid Git URLs with null error", () => {
    expect(classifyOmniInput("https://github.com/org/repo")).toEqual({
      kind: "git_url",
      value: "https://github.com/org/repo",
      error: null,
    });
    expect(classifyOmniInput("  http://127.0.0.1:8080/repo.git  ")).toEqual({
      kind: "git_url",
      value: "http://127.0.0.1:8080/repo.git",
      error: null,
    });
  });

  it("blocks malicious Git flags, ext:: syntax, whitespace URLs, and non-loopback HTTP", () => {
    expect(classifyOmniInput("--upload-pack=x")).toEqual({
      kind: "git_url",
      value: "--upload-pack=x",
      error: "git_flag_injection",
    });
    expect(classifyOmniInput("-u https://github.com/org/repo.git")).toEqual({
      kind: "git_url",
      value: "-u https://github.com/org/repo.git",
      error: "git_flag_injection",
    });
    expect(classifyOmniInput("ext::cmd")).toEqual({
      kind: "git_url",
      value: "ext::cmd",
      error: "forbidden_git_syntax",
    });
    expect(classifyOmniInput("https://github.com/org/repo name")).toEqual({
      kind: "git_url",
      value: "https://github.com/org/repo name",
      error: "whitespace_in_url",
    });
    expect(classifyOmniInput("http://example.com/repo.git")).toEqual({
      kind: "git_url",
      value: "http://example.com/repo.git",
      error: "http_non_loopback",
    });
  });

  it("validates Windows local paths and rejects invalid chars and NUL bytes", () => {
    expect(classifyOmniInput("D:\\projects\\demo")).toEqual({
      kind: "local_path",
      value: "D:\\projects\\demo",
      error: null,
    });
    expect(classifyOmniInput("D:\\projects\\bad<dir>")).toEqual({
      kind: "local_path",
      value: "D:\\projects\\bad<dir>",
      error: "invalid_path_chars",
    });
    expect(classifyOmniInput("D:\\projects\\bad>dir")).toEqual({
      kind: "local_path",
      value: "D:\\projects\\bad>dir",
      error: "invalid_path_chars",
    });
    expect(classifyOmniInput("D:\\projects\\bad\0dir")).toEqual({
      kind: "local_path",
      value: "D:\\projects\\bad\0dir",
      error: "path_nul_or_control",
    });
  });

  it("classifies plain terms in English and Chinese as search queries", () => {
    expect(classifyOmniInput("notes")).toEqual({
      kind: "search",
      value: "notes",
    });
    expect(classifyOmniInput("  番茄  ")).toEqual({
      kind: "search",
      value: "番茄",
    });
  });
});

describe("validatePillHotkeyInput", () => {
  it("exposes expected preset hotkeys and accepts all of them", () => {
    expect(PILL_HOTKEY_PRESETS).toEqual([
      "Alt+Shift+K",
      "Ctrl+Shift+K",
      "Alt+Space",
    ]);
    for (const preset of PILL_HOTKEY_PRESETS) {
      expect(validatePillHotkeyInput(preset), preset).toBeNull();
    }
  });

  it("rejects empty, missing modifier, duplicate modifier, and unknown tokens", () => {
    expect(validatePillHotkeyInput("")).toBe("empty");
    expect(validatePillHotkeyInput("   ")).toBe("empty");
    expect(validatePillHotkeyInput("K")).toBe("missing_modifier");
    expect(validatePillHotkeyInput("Alt+Alt+K")).toBe("duplicate_modifier");
    expect(validatePillHotkeyInput("Alt+Bogus")).toBe("invalid_token");
    expect(validatePillHotkeyInput("Alt+")).toBe("invalid_token");
    expect(validatePillHotkeyInput("Ctrl+K+J")).toBe("invalid_token");
  });
});

describe("applyThemeToDocument", () => {
  it("injects light wallpaper_dynamic CSS vars and data-kiln-theme attribute", () => {
    const fake = makeFakeTarget();
    const res: ThemeTokensResponse = {
      mode: "wallpaper_dynamic",
      tokens: SAMPLE_WALLPAPER_TOKENS,
    };
    applyThemeToDocument(res, false, fake.target);

    expect(fake.attrs.get("data-kiln-theme")).toBe("wallpaper_dynamic");
    expect(fake.props.get("--kiln-accent")).toBe("#1f5e7a");
    expect(fake.props.get("--kiln-accent-hover")).toBe("#164b63");
    expect(fake.props.get("--kiln-accent-soft")).toBe("#e3eef2");
    expect(fake.props.get("--kiln-accent-ink")).toBe("#ffffff");
    expect(fake.props.get("--kiln-glass-tint")).toBe(
      "rgba(230, 238, 240, 0.72)",
    );
    expect(fake.props.get("--kiln-border-tint")).toBe("#557d8f");
  });

  it("injects dark wallpaper_dynamic CSS vars when isDark is true", () => {
    const fake = makeFakeTarget();
    const res: ThemeTokensResponse = {
      mode: "wallpaper_dynamic",
      tokens: SAMPLE_WALLPAPER_TOKENS,
    };
    applyThemeToDocument(res, true, fake.target);

    expect(fake.attrs.get("data-kiln-theme")).toBe("wallpaper_dynamic");
    expect(fake.props.get("--kiln-accent")).toBe("#7fd0f2");
    expect(fake.props.get("--kiln-accent-hover")).toBe("#9be0fc");
    expect(fake.props.get("--kiln-accent-soft")).toBe("#1d323b");
    expect(fake.props.get("--kiln-accent-ink")).toBe("#1b120d");
    expect(fake.props.get("--kiln-glass-tint")).toBe(
      "rgba(32, 42, 46, 0.74)",
    );
    expect(fake.props.get("--kiln-border-tint")).toBe("#7ea9bc");
  });

  it("clears dynamic overrides and sets warm_clay even when tokens carries wallpaper colors", () => {
    const fake = makeFakeTarget();
    applyThemeToDocument(
      { mode: "wallpaper_dynamic", tokens: SAMPLE_WALLPAPER_TOKENS },
      false,
      fake.target,
    );
    expect(fake.props.size).toBeGreaterThan(0);

    applyThemeToDocument(
      { mode: "warm_clay", tokens: SAMPLE_WALLPAPER_TOKENS },
      true,
      fake.target,
    );
    expect(fake.attrs.get("data-kiln-theme")).toBe("warm_clay");
    expect(fake.props.size).toBe(0);
  });
});

describe("startThemeSubscription", () => {
  it("does not overwrite a newer theme event with a stale initial fetch", async () => {
    const fake = makeFakeTarget();
    let resolveFetch!: (res: ThemeTokensResponse) => void;
    let emitEvent!: (payload: ThemeTokensResponse) => void;
    const updates: ThemeTokensResponse[] = [];

    const dispose = startThemeSubscription({
      target: fake.target,
      isDark: () => false,
      fetchTokens: () =>
        new Promise<ThemeTokensResponse>((resolve) => {
          resolveFetch = resolve;
        }),
      listenThemeUpdated: async (handler) => {
        emitEvent = handler;
        return () => {};
      },
      onUpdate: (res) => {
        updates.push(res);
      },
    });

    await Promise.resolve();

    const newerEvent: ThemeTokensResponse = {
      mode: "warm_clay",
      tokens: SAMPLE_WALLPAPER_TOKENS,
    };
    emitEvent(newerEvent);
    expect(fake.attrs.get("data-kiln-theme")).toBe("warm_clay");
    expect(fake.props.size).toBe(0);
    expect(updates).toEqual([newerEvent]);

    resolveFetch({
      mode: "wallpaper_dynamic",
      tokens: SAMPLE_WALLPAPER_TOKENS,
    });
    await Promise.resolve();
    await Promise.resolve();

    expect(fake.attrs.get("data-kiln-theme")).toBe("warm_clay");
    expect(fake.props.size).toBe(0);
    expect(updates).toEqual([newerEvent]);

    dispose();
  });

  it("ignores initial fetch resolution after dispose", async () => {
    const fake = makeFakeTarget();
    let resolveFetch!: (res: ThemeTokensResponse) => void;
    let unlistenCalled = false;
    const updates: ThemeTokensResponse[] = [];

    const dispose = startThemeSubscription({
      target: fake.target,
      isDark: () => true,
      fetchTokens: () =>
        new Promise<ThemeTokensResponse>((resolve) => {
          resolveFetch = resolve;
        }),
      listenThemeUpdated: async () => () => {
        unlistenCalled = true;
      },
      onUpdate: (res) => {
        updates.push(res);
      },
    });

    await Promise.resolve();
    await Promise.resolve();
    dispose();
    expect(unlistenCalled).toBe(true);

    resolveFetch({
      mode: "wallpaper_dynamic",
      tokens: SAMPLE_WALLPAPER_TOKENS,
    });
    await Promise.resolve();
    await Promise.resolve();

    expect(fake.attrs.size).toBe(0);
    expect(fake.props.size).toBe(0);
    expect(updates).toEqual([]);
  });
});

describe("M5 bilingual i18n parity and completeness", () => {
  it("contains non-empty aligned pill.* and dashboard.desktop.* keys in both locales", () => {
    const zhEntries = collectLeafEntries(zhCN);
    const enEntries = collectLeafEntries(en);
    const zhMap = new Map(zhEntries);
    const enMap = new Map(enEntries);

    expect([...zhMap.keys()].sort()).toEqual([...enMap.keys()].sort());

    for (const prefix of ["pill.", "dashboard.desktop."]) {
      const zhKeys = [...zhMap.keys()].filter((k) => k.startsWith(prefix));
      expect(zhKeys.length, `expected ${prefix} keys`).toBeGreaterThan(0);
      for (const key of zhKeys) {
        const zhVal = zhMap.get(key);
        const enVal = enMap.get(key);
        expect(typeof zhVal === "string" && zhVal.trim().length > 0, `zh-CN ${key}`).toBe(true);
        expect(typeof enVal === "string" && enVal.trim().length > 0, `en ${key}`).toBe(true);
      }
    }
  });
});
