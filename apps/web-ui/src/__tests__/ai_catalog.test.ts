import { beforeEach, describe, expect, it, vi } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
  isTauri: () => false,
}));

import {
  deleteSecret,
  fetchProviderModels,
  listSecretHints,
} from "../lib/kilnApi";
import {
  AI_PROVIDER_TEMPLATES,
  AI_RETRY_POLICIES,
  DEFAULT_REASONING_LEVELS,
  buildAiConfigUpdate,
  createCustomProvider,
  createDefaultCoreProviders,
  createProviderFromTemplate,
  formatTokenCount,
  isDeletableProviderSecretKey,
  isOpenAiLoopbackUrl,
  mergeFetchedModels,
  normalizeAiConfigForUi,
  parseTokenCount,
  reorderModels,
  resolveActiveAiSelection,
  restoreDefaultModelsForProvider,
} from "../lib/aiCatalog";
import type { AiConfig, AiModelEntry } from "../lib/kilnApi";

describe("aiCatalog constants & built-in templates", () => {
  it("exports the expected retry policies and default reasoning levels", () => {
    expect(AI_RETRY_POLICIES).toEqual(["default_transient", "none", "aggressive"]);
    expect(DEFAULT_REASONING_LEVELS).toEqual([
      { level: "off", apiValue: "" },
      { level: "low", apiValue: "low" },
      { level: "medium", apiValue: "medium" },
      { level: "high", apiValue: "high" },
    ]);
  });

  it("contains strictly the 7 agreed presets and excludes Alibaba Bailian", () => {
    const ids = AI_PROVIDER_TEMPLATES.map((t) => t.templateId);
    expect(ids).toEqual([
      "openai",
      "anthropic",
      "gemini",
      "deepseek",
      "openrouter",
      "siliconflow",
      "ollama",
    ]);
    expect(ids).not.toContain("qwen-tokens-plan");
    expect(
      AI_PROVIDER_TEMPLATES.some((t) =>
        `${t.templateId} ${t.displayName} ${t.baseUrl ?? ""}`
          .toLowerCase()
          .includes("bailian"),
      ),
    ).toBe(false);

    const byId = new Map(AI_PROVIDER_TEMPLATES.map((t) => [t.templateId, t]));
    expect(byId.get("openai")?.secretKeyName).toBe("OPENAI_API_KEY");
    expect(byId.get("anthropic")?.secretKeyName).toBe("ANTHROPIC_API_KEY");
    expect(byId.get("gemini")?.secretKeyName).toBe("GEMINI_API_KEY");
    expect(byId.get("deepseek")?.secretKeyName).toBe("AI_PROVIDER_KEY_DEEPSEEK");
    expect(byId.get("openrouter")?.secretKeyName).toBe("AI_PROVIDER_KEY_OPENROUTER");
    expect(byId.get("siliconflow")?.secretKeyName).toBe("AI_PROVIDER_KEY_SILICONFLOW");
    expect(byId.get("ollama")?.secretKeyName).toBe("AI_PROVIDER_KEY_OLLAMA");
    expect(byId.get("ollama")?.baseUrl).toBe("http://127.0.0.1:11434/v1");

    const deepseekReasoner = byId
      .get("deepseek")
      ?.models.find((m) => m.id === "deepseek-reasoner");
    expect(deepseekReasoner?.reasoningEnabled).toBe(true);

    const o4Mini = byId.get("openai")?.models.find((m) => m.id === "o4-mini");
    expect(o4Mini?.reasoningEnabled).toBe(true);
  });

  it("creates 3 default core providers (openai, anthropic, gemini)", () => {
    const core = createDefaultCoreProviders();
    expect(core.map((p) => p.id)).toEqual(["openai", "anthropic", "gemini"]);
    expect(core.every((p) => p.models.length > 0)).toBe(true);
  });
});

describe("parseTokenCount & formatTokenCount", () => {
  it("parses M, K, and integer formats including decimals", () => {
    expect(parseTokenCount("1M")).toBe(1_000_000);
    expect(parseTokenCount("  1m ")).toBe(1_000_000);
    expect(parseTokenCount("1.5M")).toBe(1_500_000);
    expect(parseTokenCount("128K")).toBe(131_072);
    expect(parseTokenCount("128k")).toBe(131_072);
    expect(parseTokenCount("0.5K")).toBe(512);
    expect(parseTokenCount("4096")).toBe(4096);
  });

  it("rejects empty, zero, negative, non-numeric, and plain floats", () => {
    expect(parseTokenCount("")).toBeNull();
    expect(parseTokenCount("   ")).toBeNull();
    expect(parseTokenCount("0")).toBeNull();
    expect(parseTokenCount("0K")).toBeNull();
    expect(parseTokenCount("-128")).toBeNull();
    expect(parseTokenCount("NaN")).toBeNull();
    expect(parseTokenCount("Infinity")).toBeNull();
    expect(parseTokenCount("128KB")).toBeNull();
    expect(parseTokenCount("4096.5")).toBeNull();
    expect(parseTokenCount("abc")).toBeNull();
  });

  it("formats token counts cleanly with M, K, or plain integer", () => {
    expect(formatTokenCount(null)).toBe("");
    expect(formatTokenCount(undefined)).toBe("");
    expect(formatTokenCount(0)).toBe("");
    expect(formatTokenCount(-10)).toBe("");
    expect(formatTokenCount(1_000_000)).toBe("1M");
    expect(formatTokenCount(2_000_000)).toBe("2M");
    expect(formatTokenCount(131_072)).toBe("128K");
    expect(formatTokenCount(65_536)).toBe("64K");
    expect(formatTokenCount(200_000)).toBe("200000");
    expect(formatTokenCount(4096)).toBe("4K");
    expect(formatTokenCount(5000)).toBe("5000");
  });
});

describe("isOpenAiLoopbackUrl (Design Ruling #3)", () => {
  it("returns true only for openai_compatible with genuine loopback URLs", () => {
    expect(isOpenAiLoopbackUrl("openai_compatible", "http://127.0.0.1:11434/v1")).toBe(
      true,
    );
    expect(isOpenAiLoopbackUrl("openai_compatible", "http://localhost:11434/v1")).toBe(
      true,
    );
    expect(isOpenAiLoopbackUrl("openai_compatible", "https://[::1]:8443/v1")).toBe(true);
    expect(isOpenAiLoopbackUrl("openai_compatible", "http://127.0.0.42:8000/v1")).toBe(
      true,
    );
  });

  it("rejects anthropic and gemini even on loopback URLs", () => {
    expect(isOpenAiLoopbackUrl("anthropic", "http://127.0.0.1:8080")).toBe(false);
    expect(isOpenAiLoopbackUrl("gemini", "http://localhost:8080")).toBe(false);
  });

  it("rejects non-loopback, empty, invalid, and spoofed hostnames", () => {
    expect(isOpenAiLoopbackUrl("openai_compatible", null)).toBe(false);
    expect(isOpenAiLoopbackUrl("openai_compatible", "")).toBe(false);
    expect(isOpenAiLoopbackUrl("openai_compatible", "not a url")).toBe(false);
    expect(isOpenAiLoopbackUrl("openai_compatible", "ftp://127.0.0.1/v1")).toBe(false);
    expect(isOpenAiLoopbackUrl("openai_compatible", "https://api.openai.com/v1")).toBe(
      false,
    );
    expect(isOpenAiLoopbackUrl("openai_compatible", "http://127.0.0.1.evil.com/v1")).toBe(
      false,
    );
    expect(isOpenAiLoopbackUrl("openai_compatible", "http://localhost.evil.com/v1")).toBe(
      false,
    );
  });
});

describe("normalizeAiConfigForUi & resolveActiveAiSelection", () => {
  it("upgrades legacy flat AiConfig without providers into 3 core profiles preserving model & baseUrl", () => {
    const legacy: AiConfig = {
      provider: "anthropic",
      model: "claude-custom-test",
      baseUrl: "https://proxy.example.com",
    };
    const normalized = normalizeAiConfigForUi(legacy);
    expect(normalized.providers.map((p) => p.id)).toEqual([
      "openai",
      "anthropic",
      "gemini",
    ]);
    expect(normalized.activeProviderId).toBe("anthropic");
    expect(normalized.activeModelId).toBe("claude-custom-test");
    expect(normalized.provider).toBe("anthropic");
    expect(normalized.model).toBe("claude-custom-test");
    expect(normalized.baseUrl).toBe("https://proxy.example.com");

    const anthropic = normalized.providers.find((p) => p.id === "anthropic");
    expect(anthropic?.models[0]?.id).toBe("claude-custom-test");
    expect(anthropic?.baseUrl).toBe("https://proxy.example.com");
  });

  it("falls back cleanly when activeProviderId or activeModelId is invalid", () => {
    const providers = createDefaultCoreProviders();
    const normalized = normalizeAiConfigForUi({
      provider: "gemini",
      model: "gemini-2.5-pro",
      baseUrl: null,
      activeProviderId: "missing-provider",
      activeModelId: "missing-model",
      activeReasoningLevel: "  high ",
      providers,
    });
    expect(normalized.activeProviderId).toBe("gemini");
    expect(normalized.activeModelId).toBe("gemini-2.5-pro");
    expect(normalized.activeReasoningLevel).toBe("high");

    const selection = resolveActiveAiSelection(normalized);
    expect(selection.provider.id).toBe("gemini");
    expect(selection.model.id).toBe("gemini-2.5-pro");
    expect(selection.reasoningLevel).toBe("high");
  });
});

describe("provider creation, model restore, merge, reorder, secret validation & update", () => {
  it("generates non-colliding slugs and secretKeyNames when adding duplicate templates", () => {
    const first = createProviderFromTemplate("deepseek", ["openai", "anthropic", "gemini"]);
    expect(first.id).toBe("deepseek");
    expect(first.secretKeyName).toBe("AI_PROVIDER_KEY_DEEPSEEK");

    const second = createProviderFromTemplate("deepseek", [
      "openai",
      "anthropic",
      "gemini",
      "deepseek",
    ]);
    expect(second.id).toBe("deepseek-2");
    expect(second.secretKeyName).toBe("AI_PROVIDER_KEY_DEEPSEEK_2");

    const thirdOpenAi = createProviderFromTemplate("openai", ["openai", "openai-2"]);
    expect(thirdOpenAi.id).toBe("openai-3");
    expect(thirdOpenAi.secretKeyName).toBe("AI_PROVIDER_KEY_OPENAI_3");
  });

  it("creates unique custom providers", () => {
    const c1 = createCustomProvider(["openai", "anthropic"]);
    expect(c1.id).toBe("custom-1");
    expect(c1.secretKeyName).toBe("AI_PROVIDER_KEY_CUSTOM_1");
    expect(c1.protocol).toBe("openai_compatible");
    expect(c1.models.length).toBeGreaterThanOrEqual(1);

    const c2 = createCustomProvider(["custom-1"], "My Proxy");
    expect(c2.id).toBe("custom-2");
    expect(c2.displayName).toBe("My Proxy");
    expect(c2.secretKeyName).toBe("AI_PROVIDER_KEY_CUSTOM_2");
  });

  it("restores default models for template-backed and custom providers", () => {
    const ds = createProviderFromTemplate("deepseek", []);
    ds.models = [
      {
        id: "custom-only",
        displayName: "Custom Only",
        contextWindow: null,
        maxOutputTokens: null,
        inputs: { text: true, image: false },
        reasoningEnabled: false,
        reasoningLevels: [],
      },
    ];
    const restoredDs = restoreDefaultModelsForProvider(ds);
    expect(restoredDs.some((m) => m.id === "deepseek-reasoner")).toBe(true);

    const custom = createCustomProvider([]);
    custom.models = [];
    const restoredCustom = restoreDefaultModelsForProvider(custom);
    expect(restoredCustom.length).toBe(1);
  });

  it("mergeFetchedModels keeps existing customized fields and appends only new IDs", () => {
    const existing: AiModelEntry[] = [
      {
        id: "gpt-4o-mini",
        displayName: "My Tuned Mini",
        contextWindow: 65_536,
        maxOutputTokens: 4096,
        inputs: { text: true, image: false },
        reasoningEnabled: true,
        reasoningLevels: [{ level: "low", apiValue: "low" }],
      },
    ];
    const merged = mergeFetchedModels(existing, [
      { id: "gpt-4o-mini", displayName: "Remote Overwrite Attempt" },
      { id: "gpt-4.1-nano", displayName: "GPT-4.1 Nano" },
    ]);
    expect(merged).toHaveLength(2);
    expect(merged[0]).toEqual(existing[0]);
    expect(merged[1]).toEqual({
      id: "gpt-4.1-nano",
      displayName: "GPT-4.1 Nano",
      contextWindow: null,
      maxOutputTokens: null,
      inputs: { text: true, image: true },
      reasoningEnabled: false,
      reasoningLevels: [...DEFAULT_REASONING_LEVELS],
    });
  });

  it("reorderModels performs immutable reorder and returns original array for invalid/equal indices", () => {
    const models = createDefaultCoreProviders()[0].models;
    expect(reorderModels(models, 1, 1)).toBe(models);
    expect(reorderModels(models, -1, 1)).toBe(models);
    expect(reorderModels(models, 0, 99)).toBe(models);

    const reordered = reorderModels(models, 0, 2);
    expect(reordered).not.toBe(models);
    expect(reordered.map((m) => m.id)).toEqual([
      models[1].id,
      models[2].id,
      models[0].id,
    ]);
  });

  it("isDeletableProviderSecretKey mirrors backend deletion rules", () => {
    expect(isDeletableProviderSecretKey("AI_PROVIDER_KEY_DEEPSEEK")).toBe(true);
    expect(isDeletableProviderSecretKey("AI_PROVIDER_KEY_CUSTOM_1")).toBe(true);
    expect(isDeletableProviderSecretKey("OPENAI_API_KEY")).toBe(false);
    expect(isDeletableProviderSecretKey("ANTHROPIC_API_KEY")).toBe(false);
    expect(isDeletableProviderSecretKey("GEMINI_API_KEY")).toBe(false);
    expect(isDeletableProviderSecretKey("AI_PROVIDER_KEY_")).toBe(false);
    expect(isDeletableProviderSecretKey(`AI_PROVIDER_KEY_${"A".repeat(90)}`)).toBe(
      false,
    );
  });

  it("buildAiConfigUpdate syncs flat legacy mirrors from active provider and model", () => {
    const ds = createProviderFromTemplate("deepseek", []);
    const providers = [...createDefaultCoreProviders(), ds];
    const updated = buildAiConfigUpdate(providers, "deepseek", "deepseek-reasoner", "high");
    expect(updated.activeProviderId).toBe("deepseek");
    expect(updated.activeModelId).toBe("deepseek-reasoner");
    expect(updated.activeReasoningLevel).toBe("high");
    expect(updated.provider).toBe("openai_compatible");
    expect(updated.model).toBe("deepseek-reasoner");
    expect(updated.baseUrl).toBe("https://api.deepseek.com/v1");
  });
});

describe("kilnApi Task 4 RPC wrappers", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("listSecretHints invokes list_secret_hints", async () => {
    invokeMock.mockResolvedValueOnce({ OPENAI_API_KEY: "sk-ab...yz" });
    const hints = await listSecretHints();
    expect(invokeMock).toHaveBeenCalledWith("list_secret_hints");
    expect(hints).toEqual({ OPENAI_API_KEY: "sk-ab...yz" });
  });

  it("deleteSecret invokes delete_secret with key", async () => {
    invokeMock.mockResolvedValueOnce({ ok: true });
    await deleteSecret("AI_PROVIDER_KEY_DEEPSEEK");
    expect(invokeMock).toHaveBeenCalledWith("delete_secret", {
      key: "AI_PROVIDER_KEY_DEEPSEEK",
    });
  });

  it("fetchProviderModels invokes fetch_provider_models with normalized nullable params", async () => {
    invokeMock.mockResolvedValueOnce([
      { id: "deepseek-chat", displayName: "DeepSeek Chat" },
    ]);
    const models = await fetchProviderModels({
      protocol: "openai_compatible",
      baseUrl: "https://api.deepseek.com/v1",
      secretKeyName: "AI_PROVIDER_KEY_DEEPSEEK",
    });
    expect(invokeMock).toHaveBeenCalledWith("fetch_provider_models", {
      protocol: "openai_compatible",
      baseUrl: "https://api.deepseek.com/v1",
      secretKeyName: "AI_PROVIDER_KEY_DEEPSEEK",
      apiKeyOverride: null,
    });
    expect(models).toEqual([{ id: "deepseek-chat", displayName: "DeepSeek Chat" }]);
  });
});

describe("aiSettings & companion.modelSwitcher i18n keys", () => {
  it("has non-empty aligned keys for all Task 4 aiSettings and companion.modelSwitcher entries", () => {
    const requiredAiKeys = [
      "addProvider",
      "customProvider",
      "setAsActive",
      "activeBadge",
      "deleteProvider",
      "deleteProviderConfirm",
      "providerKeyReady",
      "providerKeyMissing",
      "loopbackNoKeyHint",
      "savedKeyHint",
      "keyPlaceholderEmpty",
      "showDraftKey",
      "hideDraftKey",
      "customSettingsToggle",
      "displayNameLabel",
      "displayNamePlaceholder",
      "protocolLabel",
      "protocols.openai_compatible",
      "protocols.anthropic",
      "protocols.gemini",
      "retryPolicyLabel",
      "retryPolicies.default_transient",
      "retryPolicies.none",
      "retryPolicies.aggressive",
      "catalogTitle",
      "catalogCustomized",
      "catalogCount",
      "restoreDefaults",
      "fetchModels",
      "fetchingModels",
      "fetchModelsEmpty",
      "fetchModelsImport",
      "fetchModelsSearchPlaceholder",
      "fetchModelsAlreadyAdded",
      "addModel",
      "modelIdPlaceholder",
      "modelDisplayNamePlaceholder",
      "setActiveModel",
      "moveModelUp",
      "moveModelDown",
      "dragToReorder",
      "expandModelDetails",
      "collapseModelDetails",
      "deleteModel",
      "contextWindowLabel",
      "contextWindowPlaceholder",
      "maxOutputTokensLabel",
      "maxOutputTokensPlaceholder",
      "inputTypesLabel",
      "inputText",
      "inputImage",
      "reasoningLabel",
      "reasoningHint",
      "reasoningTierCol",
      "reasoningApiValueCol",
      "reasoningOffPlaceholder",
      "addReasoningTier",
      "removeReasoningTier",
      "validationInvalidToken",
      "validationDuplicateModel",
      "validationOutputExceedsContext",
    ];

    const getPath = (obj: Record<string, unknown>, path: string): unknown =>
      path.split(".").reduce<unknown>((acc, seg) => {
        if (acc && typeof acc === "object") {
          return (acc as Record<string, unknown>)[seg];
        }
        return undefined;
      }, obj);

    for (const k of requiredAiKeys) {
      const zhVal = getPath(zhCN.aiSettings as Record<string, unknown>, k);
      const enVal = getPath(en.aiSettings as Record<string, unknown>, k);
      expect(typeof zhVal, `zh-CN aiSettings.${k}`).toBe("string");
      expect(typeof enVal, `en aiSettings.${k}`).toBe("string");
      expect((zhVal as string).trim().length, `zh-CN aiSettings.${k}`).toBeGreaterThan(0);
      expect((enVal as string).trim().length, `en aiSettings.${k}`).toBeGreaterThan(0);
    }

    expect(en.aiSettings.protocols.openai_compatible).toBe("OpenAI Chat Completions");
    expect(en.aiSettings.protocols.anthropic).toBe("Anthropic Messages");
    expect(en.aiSettings.protocols.gemini).toBe("Google Gemini");

    const switcherKeys = [
      "label",
      "reasoningLabel",
      "reasoningOff",
      "switching",
      "visionDisabledTitle",
      "visionDisabledHint",
      "removeScreenshot",
    ];
    for (const k of switcherKeys) {
      const zhVal = getPath(
        (zhCN.companion as Record<string, unknown>).modelSwitcher as Record<string, unknown>,
        k,
      );
      const enVal = getPath(
        (en.companion as Record<string, unknown>).modelSwitcher as Record<string, unknown>,
        k,
      );
      expect(typeof zhVal, `zh-CN companion.modelSwitcher.${k}`).toBe("string");
      expect(typeof enVal, `en companion.modelSwitcher.${k}`).toBe("string");
      expect(
        (zhVal as string).trim().length,
        `zh-CN companion.modelSwitcher.${k}`,
      ).toBeGreaterThan(0);
      expect(
        (enVal as string).trim().length,
        `en companion.modelSwitcher.${k}`,
      ).toBeGreaterThan(0);
    }
  });
});
