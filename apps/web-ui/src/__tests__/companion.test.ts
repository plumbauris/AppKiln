import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import {
  normalizeAiConfigForUi,
  resolveActiveAiSelection,
} from "../lib/aiCatalog";
import { hasConfiguredAiKey } from "../lib/homeView";
import {
  formatPickedElementSummary,
  normalizeAnnotationBox,
  parseCompanionParams,
  stripDataUrlPrefix,
} from "../lib/fictilApi";
import type { AiConfig, PickedElementInfo, Settings } from "../lib/fictilApi";

function collectKeys(obj: Record<string, unknown>, prefix = ""): string[] {
  return Object.entries(obj).flatMap(([k, v]) => {
    const key = prefix ? `${prefix}.${k}` : k;
    return v && typeof v === "object" && !Array.isArray(v)
      ? collectKeys(v as Record<string, unknown>, key)
      : [key];
  });
}

function makePickedElement(overrides: Partial<PickedElementInfo> = {}): PickedElementInfo {
  return {
    selector: "button#submit-btn",
    tag_name: "button",
    text: "Save changes",
    rect: { x: 12, y: 24, width: 120, height: 40 },
    computed_style: { color: "rgb(255, 255, 255)" },
    framework_hint: "react",
    page_url: "http://demo.fictil.local/",
    ...overrides,
  };
}

describe("parseCompanionParams", () => {
  it("parses valid appId and standalone=1 flag", () => {
    expect(parseCompanionParams("?appId=a1b2c3d4&standalone=1")).toEqual({
      appId: "a1b2c3d4",
      standalone: true,
    });
    expect(parseCompanionParams("appId=my-app_01&standalone=true")).toEqual({
      appId: "my-app_01",
      standalone: true,
    });
  });

  it("defaults standalone to false and trims appId", () => {
    expect(parseCompanionParams("?appId=%20demo-1%20")).toEqual({
      appId: "demo-1",
      standalone: false,
    });
    expect(parseCompanionParams("?appId=demo-1&standalone=0")).toEqual({
      appId: "demo-1",
      standalone: false,
    });
  });

  it("rejects empty, whitespace-only, or unsafe appId values", () => {
    expect(parseCompanionParams("")).toEqual({ appId: null, standalone: false });
    expect(parseCompanionParams("?standalone=1")).toEqual({ appId: null, standalone: true });
    expect(parseCompanionParams("?appId=")).toEqual({ appId: null, standalone: false });
    expect(parseCompanionParams("?appId=%20%20")).toEqual({ appId: null, standalone: false });
    expect(parseCompanionParams("?appId=../escape")).toEqual({ appId: null, standalone: false });
    expect(parseCompanionParams("?appId=bad%20id")).toEqual({ appId: null, standalone: false });
  });
});

describe("normalizeAnnotationBox", () => {
  it("normalizes forward and reverse drags into positive boxes", () => {
    expect(normalizeAnnotationBox({ x: 10, y: 20 }, { x: 110, y: 80 })).toEqual({
      x: 10,
      y: 20,
      width: 100,
      height: 60,
    });
    // Right-to-left and bottom-to-top
    expect(normalizeAnnotationBox({ x: 110, y: 80 }, { x: 10, y: 20 })).toEqual({
      x: 10,
      y: 20,
      width: 100,
      height: 60,
    });
    // Right-to-left, top-to-bottom
    expect(normalizeAnnotationBox({ x: 90, y: 15 }, { x: 40, y: 65 })).toEqual({
      x: 40,
      y: 15,
      width: 50,
      height: 50,
    });
  });

  it("rejects zero-area clicks and drags smaller than 4px", () => {
    expect(normalizeAnnotationBox({ x: 50, y: 50 }, { x: 50, y: 50 })).toBeNull();
    expect(normalizeAnnotationBox({ x: 50, y: 50 }, { x: 53.9, y: 80 })).toBeNull();
    expect(normalizeAnnotationBox({ x: 50, y: 50 }, { x: 80, y: 53.5 })).toBeNull();
    expect(normalizeAnnotationBox({ x: 50, y: 50 }, { x: 54, y: 54 })).toEqual({
      x: 50,
      y: 50,
      width: 4,
      height: 4,
    });
  });

  it("clamps out-of-bounds pointer coordinates to image dimensions", () => {
    expect(
      normalizeAnnotationBox({ x: -25, y: -10 }, { x: 450, y: 260 }, { width: 400, height: 200 }),
    ).toEqual({
      x: 0,
      y: 0,
      width: 400,
      height: 200,
    });
    expect(
      normalizeAnnotationBox({ x: 420, y: 210 }, { x: 398, y: 198 }, { width: 400, height: 200 }),
    ).toBeNull();
    expect(
      normalizeAnnotationBox({ x: 10, y: 10 }, { x: 50, y: 50 }, { width: 0, height: 100 }),
    ).toBeNull();
    expect(
      normalizeAnnotationBox({ x: Number.NaN, y: 10 }, { x: 50, y: 50 }, { width: 100, height: 100 }),
    ).toBeNull();
  });
});

describe("stripDataUrlPrefix", () => {
  it("strips PNG data URL prefix and trims whitespace", () => {
    expect(stripDataUrlPrefix("data:image/png;base64,iVBORw0KGgo=")).toBe("iVBORw0KGgo=");
    expect(stripDataUrlPrefix("  DATA:IMAGE/PNG;BASE64,iVBORw0KGgo=  ")).toBe("iVBORw0KGgo=");
  });

  it("returns raw base64 unchanged and ignores non-PNG prefixes", () => {
    expect(stripDataUrlPrefix("iVBORw0KGgo=")).toBe("iVBORw0KGgo=");
    expect(stripDataUrlPrefix("  abc123==  ")).toBe("abc123==");
    expect(stripDataUrlPrefix("data:text/html;base64,PGI+aGk8L2I+")).toBe(
      "data:text/html;base64,PGI+aGk8L2I+",
    );
  });
});

describe("formatPickedElementSummary", () => {
  it("formats tag, selector, and text cleanly without duplicating tag prefix", () => {
    expect(formatPickedElementSummary(makePickedElement())).toBe(
      'button#submit-btn · "Save changes"',
    );
    expect(
      formatPickedElementSummary(makePickedElement({ selector: "#save", tag_name: "button", text: "" })),
    ).toBe("button #save");
  });

  it("truncates long element text cleanly and collapses newlines", () => {
    const summary = formatPickedElementSummary(
      makePickedElement({
        text: "First line\nSecond line with lots of extra button caption text for testing",
      }),
      24,
    );
    expect(summary).toBe('button#submit-btn · "First line Second line …"');
  });

  it("keeps HTML and script payloads intact as inert plain text", () => {
    const xssPayload = "<script>alert(1)</script>";
    const summary = formatPickedElementSummary(
      makePickedElement({
        selector: '<img src=x onerror=alert(1)>',
        tag_name: "div",
        text: xssPayload,
      }),
      60,
    );
    expect(summary).toContain("<script>alert(1)</script>");
    expect(summary).toContain("<img src=x onerror=alert(1)>");
  });
});

describe("M2 i18n namespaces and key parity", () => {
  it("includes companion, annotator, timeline, and dashboard.border keys in both locales", () => {
    const zhKeys = collectKeys(zhCN);
    const enKeys = collectKeys(en);
    for (const prefix of [
      "companion.",
      "annotator.",
      "timeline.",
      "dashboard.border.",
    ]) {
      expect(
        zhKeys.some((k) => k.startsWith(prefix)),
        `zh-CN missing ${prefix}`,
      ).toBe(true);
      expect(
        enKeys.some((k) => k.startsWith(prefix)),
        `en missing ${prefix}`,
      ).toBe(true);
    }
    expect(zhKeys).toContain("apps.actions.customize");
    expect(enKeys).toContain("apps.actions.customize");
    expect(zhKeys).toContain("companion.modelSwitcher.emptyOption");
    expect(enKeys).toContain("companion.modelSwitcher.emptyOption");
    const zhEmpty = (
      zhCN as { companion?: { modelSwitcher?: { emptyOption?: string } } }
    ).companion?.modelSwitcher?.emptyOption;
    const enEmpty = (
      en as { companion?: { modelSwitcher?: { emptyOption?: string } } }
    ).companion?.modelSwitcher?.emptyOption;
    expect(typeof zhEmpty).toBe("string");
    expect(typeof enEmpty).toBe("string");
    expect(zhEmpty!.trim().length).toBeGreaterThan(0);
    expect(enEmpty!.trim().length).toBeGreaterThan(0);
  });
});

function makeSettingsWithAi(ai: AiConfig): Settings {
  return {
    language: "zh-CN",
    mirrorPreset: "china",
    mirrorConfig: {
      npmRegistry: null,
      pypiIndexUrl: null,
      uvPythonMirror: null,
      githubProxyPrefix: null,
    },
    ai,
    inheritSystemProxy: true,
    idleExitSecs: 0,
    trayKeepAlive: true,
    borderWidthPx: 2,
    borderVisible: true,
    downloadDir: null,
    themeMode: "warm_clay",
    pillEnabled: true,
    pillAutoHide: false,
    pillHotkey: "Ctrl+Shift+Space",
    autostartEnabled: false,
    autoTileCompanion: true,
  };
}

describe("Companion empty AI provider/model null-safety", () => {
  it("handles empty providers cleanly without throwing and produces no selectable models", () => {
    const emptyAi: AiConfig = {
      provider: "openai_compatible",
      model: "",
      baseUrl: null,
      activeProviderId: "",
      activeModelId: "",
      activeReasoningLevel: null,
      providers: [],
    };

    const normalized = normalizeAiConfigForUi(emptyAi);
    const selectableProviders = normalized.providers.filter(
      (p) => p.models.length > 0,
    );
    const selection = resolveActiveAiSelection(emptyAi);
    const visionBlocked = Boolean(
      selection.model && !selection.model.inputs.image && true,
    );

    expect(selection).toEqual({
      provider: null,
      model: null,
      reasoningLevel: null,
    });
    expect(selectableProviders).toEqual([]);
    expect(visionBlocked).toBe(false);
    expect(
      hasConfiguredAiKey(makeSettingsWithAi(emptyAi), ["OPENAI_API_KEY"]),
    ).toBe(false);
  });

  it("handles a configured provider with zero models cleanly without throwing", () => {
    const providerWithoutModels: AiConfig = {
      provider: "openai_compatible",
      model: "",
      baseUrl: "http://127.0.0.1:11434/v1",
      activeProviderId: "ollama",
      activeModelId: "",
      activeReasoningLevel: null,
      providers: [
        {
          id: "ollama",
          displayName: "Ollama",
          protocol: "openai_compatible",
          baseUrl: "http://127.0.0.1:11434/v1",
          secretKeyName: "AI_PROVIDER_KEY_OLLAMA",
          retryPolicy: "default_transient",
          templateId: "ollama",
          models: [],
        },
      ],
    };

    const normalized = normalizeAiConfigForUi(providerWithoutModels);
    const selectableProviders = normalized.providers.filter(
      (p) => p.models.length > 0,
    );
    const selection = resolveActiveAiSelection(providerWithoutModels);
    const visionBlocked = Boolean(
      selection.model && !selection.model.inputs.image && true,
    );

    expect(selection.provider?.id).toBe("ollama");
    expect(selection.model).toBeNull();
    expect(selection.reasoningLevel).toBeNull();
    expect(selectableProviders).toEqual([]);
    expect(visionBlocked).toBe(false);
    expect(
      hasConfiguredAiKey(makeSettingsWithAi(providerWithoutModels), [
        "AI_PROVIDER_KEY_OLLAMA",
      ]),
    ).toBe(false);
  });
});
