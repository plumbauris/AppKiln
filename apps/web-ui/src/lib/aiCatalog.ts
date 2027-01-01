import { AI_PROVIDER_SECRET_KEYS } from "./kilnApi";
import type {
  AiConfig,
  AiModelEntry,
  AiProviderKind,
  AiProviderProfile,
  AiReasoningLevelOption,
  AiRetryPolicy,
  FetchedModelInfo,
  NormalizedAiConfig,
} from "./kilnApi";

export const AI_RETRY_POLICIES: readonly AiRetryPolicy[] = [
  "default_transient",
  "none",
  "aggressive",
] as const;

export const DEFAULT_REASONING_LEVELS: readonly AiReasoningLevelOption[] = [
  { level: "off", apiValue: "" },
  { level: "low", apiValue: "low" },
  { level: "medium", apiValue: "medium" },
  { level: "high", apiValue: "high" },
] as const;

export interface AiProviderTemplate {
  templateId: string;
  defaultId: string;
  displayName: string;
  protocol: AiProviderKind;
  baseUrl: string | null;
  secretKeyName: string;
  models: AiModelEntry[];
}

function cloneReasoningLevels(
  levels: readonly AiReasoningLevelOption[],
): AiReasoningLevelOption[] {
  return levels.map((opt) => ({ level: opt.level, apiValue: opt.apiValue }));
}

function cloneModelEntry(model: AiModelEntry): AiModelEntry {
  return {
    id: model.id,
    displayName: model.displayName,
    contextWindow: model.contextWindow,
    maxOutputTokens: model.maxOutputTokens,
    inputs: {
      text: Boolean(model.inputs?.text ?? true),
      image: Boolean(model.inputs?.image ?? true),
    },
    reasoningEnabled: Boolean(model.reasoningEnabled),
    reasoningLevels: cloneReasoningLevels(model.reasoningLevels ?? []),
  };
}

function cloneProviderProfile(profile: AiProviderProfile): AiProviderProfile {
  return {
    id: profile.id,
    displayName: profile.displayName,
    protocol: profile.protocol,
    baseUrl: profile.baseUrl,
    secretKeyName: profile.secretKeyName,
    retryPolicy: profile.retryPolicy,
    templateId: profile.templateId,
    models: profile.models.map(cloneModelEntry),
  };
}

export const AI_PROVIDER_TEMPLATES: readonly AiProviderTemplate[] = [
  {
    templateId: "openai",
    defaultId: "openai",
    displayName: "OpenAI",
    protocol: "openai_compatible",
    baseUrl: null,
    secretKeyName: "OPENAI_API_KEY",
    models: [
      {
        id: "gpt-4o-mini",
        displayName: "GPT-4o mini",
        contextWindow: 128_000,
        maxOutputTokens: 16_384,
        inputs: { text: true, image: true },
        reasoningEnabled: false,
        reasoningLevels: [],
      },
      {
        id: "gpt-4.1",
        displayName: "GPT-4.1",
        contextWindow: 1_000_000,
        maxOutputTokens: 32_768,
        inputs: { text: true, image: true },
        reasoningEnabled: false,
        reasoningLevels: [],
      },
      {
        id: "o4-mini",
        displayName: "o4-mini",
        contextWindow: 200_000,
        maxOutputTokens: 100_000,
        inputs: { text: true, image: true },
        reasoningEnabled: true,
        reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
      },
    ],
  },
  {
    templateId: "anthropic",
    defaultId: "anthropic",
    displayName: "Anthropic",
    protocol: "anthropic",
    baseUrl: null,
    secretKeyName: "ANTHROPIC_API_KEY",
    models: [
      {
        id: "claude-sonnet-4-5",
        displayName: "Claude Sonnet 4.5",
        contextWindow: 200_000,
        maxOutputTokens: 64_000,
        inputs: { text: true, image: true },
        reasoningEnabled: true,
        reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
      },
      {
        id: "claude-opus-4-1",
        displayName: "Claude Opus 4.1",
        contextWindow: 200_000,
        maxOutputTokens: 32_000,
        inputs: { text: true, image: true },
        reasoningEnabled: true,
        reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
      },
    ],
  },
  {
    templateId: "gemini",
    defaultId: "gemini",
    displayName: "Google Gemini",
    protocol: "gemini",
    baseUrl: null,
    secretKeyName: "GEMINI_API_KEY",
    models: [
      {
        id: "gemini-2.5-flash",
        displayName: "Gemini 2.5 Flash",
        contextWindow: 1_000_000,
        maxOutputTokens: 65_536,
        inputs: { text: true, image: true },
        reasoningEnabled: true,
        reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
      },
      {
        id: "gemini-2.5-pro",
        displayName: "Gemini 2.5 Pro",
        contextWindow: 1_000_000,
        maxOutputTokens: 65_536,
        inputs: { text: true, image: true },
        reasoningEnabled: true,
        reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
      },
    ],
  },
  {
    templateId: "deepseek",
    defaultId: "deepseek",
    displayName: "DeepSeek",
    protocol: "openai_compatible",
    baseUrl: "https://api.deepseek.com/v1",
    secretKeyName: "AI_PROVIDER_KEY_DEEPSEEK",
    models: [
      {
        id: "deepseek-chat",
        displayName: "DeepSeek Chat",
        contextWindow: 65_536,
        maxOutputTokens: 8_192,
        inputs: { text: true, image: false },
        reasoningEnabled: false,
        reasoningLevels: [],
      },
      {
        id: "deepseek-reasoner",
        displayName: "DeepSeek Reasoner",
        contextWindow: 65_536,
        maxOutputTokens: 32_768,
        inputs: { text: true, image: false },
        reasoningEnabled: true,
        reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
      },
    ],
  },
  {
    templateId: "openrouter",
    defaultId: "openrouter",
    displayName: "OpenRouter",
    protocol: "openai_compatible",
    baseUrl: "https://openrouter.ai/api/v1",
    secretKeyName: "AI_PROVIDER_KEY_OPENROUTER",
    models: [
      {
        id: "openai/gpt-4o-mini",
        displayName: "GPT-4o mini (OpenRouter)",
        contextWindow: 128_000,
        maxOutputTokens: 16_384,
        inputs: { text: true, image: true },
        reasoningEnabled: false,
        reasoningLevels: [],
      },
      {
        id: "anthropic/claude-sonnet-4-5",
        displayName: "Claude Sonnet 4.5 (OpenRouter)",
        contextWindow: 200_000,
        maxOutputTokens: 64_000,
        inputs: { text: true, image: true },
        reasoningEnabled: true,
        reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
      },
    ],
  },
  {
    templateId: "siliconflow",
    defaultId: "siliconflow",
    displayName: "SiliconFlow",
    protocol: "openai_compatible",
    baseUrl: "https://api.siliconflow.cn/v1",
    secretKeyName: "AI_PROVIDER_KEY_SILICONFLOW",
    models: [
      {
        id: "Qwen/Qwen2.5-72B-Instruct",
        displayName: "Qwen2.5 72B Instruct",
        contextWindow: 131_072,
        maxOutputTokens: 8_192,
        inputs: { text: true, image: false },
        reasoningEnabled: false,
        reasoningLevels: [],
      },
      {
        id: "deepseek-ai/DeepSeek-R1",
        displayName: "DeepSeek R1 (SiliconFlow)",
        contextWindow: 65_536,
        maxOutputTokens: 16_384,
        inputs: { text: true, image: false },
        reasoningEnabled: true,
        reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
      },
    ],
  },
  {
    templateId: "ollama",
    defaultId: "ollama",
    displayName: "Ollama",
    protocol: "openai_compatible",
    baseUrl: "http://127.0.0.1:11434/v1",
    secretKeyName: "AI_PROVIDER_KEY_OLLAMA",
    models: [
      {
        id: "qwen2.5-coder:7b",
        displayName: "Qwen2.5 Coder 7B",
        contextWindow: 32_768,
        maxOutputTokens: 8_192,
        inputs: { text: true, image: false },
        reasoningEnabled: false,
        reasoningLevels: [],
      },
      {
        id: "llama3.2-vision",
        displayName: "Llama 3.2 Vision",
        contextWindow: 131_072,
        maxOutputTokens: 8_192,
        inputs: { text: true, image: true },
        reasoningEnabled: false,
        reasoningLevels: [],
      },
    ],
  },
] as const;

const CORE_TEMPLATE_IDS = new Set(["openai", "anthropic", "gemini"]);
const TOKEN_COUNT_RE = /^(\d+(?:\.\d+)?)\s*([KkMm])?$/;
const IPV4_QUAD_RE = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/;
const DELETABLE_PROVIDER_KEY_RE = /^AI_PROVIDER_KEY_[A-Za-z0-9_-]+$/;

function cleanOptionalString(value: string | null | undefined): string | null {
  if (typeof value !== "string") {
    return null;
  }
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function defaultProviderIdForProtocol(protocol: AiProviderKind): string {
  switch (protocol) {
    case "openai_compatible":
      return "openai";
    case "anthropic":
      return "anthropic";
    case "gemini":
      return "gemini";
  }
}

function normalizeReasoningLevels(
  levels: readonly AiReasoningLevelOption[] | undefined,
): AiReasoningLevelOption[] {
  if (!levels || levels.length === 0) {
    return [];
  }
  const seen = new Set<string>();
  const out: AiReasoningLevelOption[] = [];
  for (const opt of levels) {
    const level = (opt.level ?? "").trim();
    const key = level.toLowerCase();
    if (!level || seen.has(key)) {
      continue;
    }
    seen.add(key);
    out.push({
      level,
      apiValue: (opt.apiValue ?? "").trim(),
    });
  }
  return out;
}

function templateToProfile(
  tpl: AiProviderTemplate,
  idOverride?: string,
  secretKeyOverride?: string,
): AiProviderProfile {
  return {
    id: idOverride ?? tpl.defaultId,
    displayName: tpl.displayName,
    protocol: tpl.protocol,
    baseUrl: tpl.baseUrl,
    secretKeyName: secretKeyOverride ?? tpl.secretKeyName,
    retryPolicy: "default_transient",
    templateId: tpl.templateId,
    models: tpl.models.map(cloneModelEntry),
  };
}

/**
 * Parses human-friendly token counts (`"1M"`, `"128K"`, `"0.5K"`, `"4096"`) into positive integers.
 */
export function parseTokenCount(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return null;
  }
  const match = TOKEN_COUNT_RE.exec(trimmed);
  if (!match) {
    return null;
  }
  const num = Number(match[1]);
  const suffix = match[2]?.toUpperCase();
  if (!Number.isFinite(num) || num <= 0) {
    return null;
  }
  if (!suffix && !Number.isInteger(num)) {
    return null;
  }
  const multiplier = suffix === "M" ? 1_000_000 : suffix === "K" ? 1024 : 1;
  const result = Math.round(num * multiplier);
  if (!Number.isSafeInteger(result) || result <= 0) {
    return null;
  }
  return result;
}

/**
 * Formats a token count cleanly using `M` (base 1,000,000), `K` (base 1,024), or a plain integer.
 */
export function formatTokenCount(value: number | null | undefined): string {
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) {
    return "";
  }
  if (value % 1_000_000 === 0) {
    return `${value / 1_000_000}M`;
  }
  if (value % 1024 === 0) {
    return `${value / 1024}K`;
  }
  return `${value}`;
}

/**
 * Returns true ONLY when `protocol === "openai_compatible"` and `baseUrl` parses as an `http:`/`https:`
 * URL pointing to a genuine loopback host (`localhost`, `127.0.0.0/8`, `::1`, or `[::1]`).
 */
export function isOpenAiLoopbackUrl(
  protocol: AiProviderKind,
  baseUrl: string | null | undefined,
): boolean {
  if (protocol !== "openai_compatible" || typeof baseUrl !== "string") {
    return false;
  }
  const trimmed = baseUrl.trim();
  if (!trimmed) {
    return false;
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return false;
  }
  const host = parsed.hostname.toLowerCase();
  if (host === "localhost" || host === "::1" || host === "[::1]") {
    return true;
  }
  const ipv4Match = IPV4_QUAD_RE.exec(host);
  if (!ipv4Match) {
    return false;
  }
  const octets = [
    Number(ipv4Match[1]),
    Number(ipv4Match[2]),
    Number(ipv4Match[3]),
    Number(ipv4Match[4]),
  ];
  if (octets.some((octet) => octet < 0 || octet > 255)) {
    return false;
  }
  return octets[0] === 127;
}

/**
 * Creates the 3 default core provider profiles (`openai`, `anthropic`, `gemini`).
 */
export function createDefaultCoreProviders(): AiProviderProfile[] {
  return AI_PROVIDER_TEMPLATES.filter((tpl) =>
    CORE_TEMPLATE_IDS.has(tpl.templateId),
  ).map((tpl) => templateToProfile(tpl));
}

/**
 * Mirrors `kiln_core::settings::AiConfig::normalize_in_place` for UI rendering and editing.
 */
export function normalizeAiConfigForUi(
  ai: AiConfig | undefined,
): NormalizedAiConfig {
  const coreDefaults = createDefaultCoreProviders();

  if (!ai) {
    const firstProvider = coreDefaults[0];
    return {
      provider: firstProvider.protocol,
      model: firstProvider.models[0].id,
      baseUrl: firstProvider.baseUrl,
      activeProviderId: firstProvider.id,
      activeModelId: firstProvider.models[0].id,
      activeReasoningLevel: null,
      providers: coreDefaults,
    };
  }

  let providers: AiProviderProfile[];
  let initialActiveProviderId = (ai.activeProviderId ?? "").trim();
  let initialActiveModelId = (ai.activeModelId ?? "").trim();

  if (!ai.providers || ai.providers.length === 0) {
    providers = coreDefaults;
    const targetId = defaultProviderIdForProtocol(ai.provider);
    const target = providers.find((p) => p.id === targetId) ?? providers[0];
    target.baseUrl = cleanOptionalString(ai.baseUrl);

    const legacyModel = (ai.model ?? "").trim();
    if (legacyModel) {
      if (!target.models.some((m) => m.id === legacyModel)) {
        target.models.unshift({
          id: legacyModel,
          displayName: legacyModel,
          contextWindow: null,
          maxOutputTokens: null,
          inputs: { text: true, image: true },
          reasoningEnabled: false,
          reasoningLevels: [],
        });
      }
      initialActiveModelId = legacyModel;
    } else if (target.models[0]) {
      initialActiveModelId = target.models[0].id;
    }
    initialActiveProviderId = target.id;
  } else {
    const seenProviderIds = new Set<string>();
    providers = ai.providers.map((raw, idx) => {
      const protocol = raw.protocol ?? "openai_compatible";
      let id = (raw.id ?? "").trim();
      if (!id) {
        id = defaultProviderIdForProtocol(protocol);
      }
      if (seenProviderIds.has(id)) {
        let suffix = idx + 1;
        let candidate = `${id}-${suffix}`;
        while (seenProviderIds.has(candidate)) {
          suffix += 1;
          candidate = `${id}-${suffix}`;
        }
        id = candidate;
      }
      seenProviderIds.add(id);

      const displayName = (raw.displayName ?? "").trim() || id;
      const baseUrl = cleanOptionalString(raw.baseUrl);
      const templateId = cleanOptionalString(raw.templateId);
      const secretKeyName =
        (raw.secretKeyName ?? "").trim() || AI_PROVIDER_SECRET_KEYS[protocol];
      const retryPolicy: AiRetryPolicy = AI_RETRY_POLICIES.includes(
        raw.retryPolicy,
      )
        ? raw.retryPolicy
        : "default_transient";

      const seenModels = new Set<string>();
      const models: AiModelEntry[] = [];
      for (const rawModel of raw.models ?? []) {
        const modelId = (rawModel.id ?? "").trim();
        if (!modelId || seenModels.has(modelId)) {
          continue;
        }
        seenModels.add(modelId);
        models.push({
          id: modelId,
          displayName: (rawModel.displayName ?? "").trim() || modelId,
          contextWindow: rawModel.contextWindow ?? null,
          maxOutputTokens: rawModel.maxOutputTokens ?? null,
          inputs: {
            text: Boolean(rawModel.inputs?.text ?? true),
            image: Boolean(rawModel.inputs?.image ?? true),
          },
          reasoningEnabled: Boolean(rawModel.reasoningEnabled),
          reasoningLevels: normalizeReasoningLevels(rawModel.reasoningLevels),
        });
      }

      if (models.length === 0) {
        const fallbackModel = coreDefaults.find((p) => p.protocol === protocol)
          ?.models[0];
        if (fallbackModel) {
          models.push(cloneModelEntry(fallbackModel));
        }
      }

      return {
        id,
        displayName,
        protocol,
        baseUrl,
        secretKeyName,
        retryPolicy,
        templateId,
        models,
      };
    });
  }

  const activeProvider =
    providers.find((p) => p.id === initialActiveProviderId) ??
    providers.find((p) => p.protocol === ai.provider) ??
    providers[0];

  const flatModel = (ai.model ?? "").trim();
  const activeModel =
    activeProvider.models.find((m) => m.id === initialActiveModelId) ??
    activeProvider.models.find((m) => m.id === flatModel) ??
    activeProvider.models[0];

  const activeReasoningLevel = cleanOptionalString(ai.activeReasoningLevel);

  return {
    provider: activeProvider.protocol,
    model: activeModel.id,
    baseUrl: activeProvider.baseUrl,
    activeProviderId: activeProvider.id,
    activeModelId: activeModel.id,
    activeReasoningLevel,
    providers,
  };
}

/**
 * Resolves the active provider profile, active model entry, and active reasoning level from `AiConfig`.
 */
export function resolveActiveAiSelection(ai: AiConfig | undefined): {
  provider: AiProviderProfile;
  model: AiModelEntry;
  reasoningLevel: string | null;
} {
  const normalized = normalizeAiConfigForUi(ai);
  const provider =
    normalized.providers.find((p) => p.id === normalized.activeProviderId) ??
    normalized.providers[0];
  const model =
    provider.models.find((m) => m.id === normalized.activeModelId) ??
    provider.models[0];
  return {
    provider,
    model,
    reasoningLevel: normalized.activeReasoningLevel,
  };
}

/**
 * Creates a new provider profile from one of the 7 built-in templates, guaranteeing a unique slug
 * and non-colliding `AI_PROVIDER_KEY_<UPPER_SLUG>` secret slot if the default ID already exists.
 */
export function createProviderFromTemplate(
  templateId: string,
  existingIds: readonly string[],
): AiProviderProfile {
  const template = AI_PROVIDER_TEMPLATES.find(
    (tpl) => tpl.templateId === templateId,
  );
  if (!template) {
    throw new Error(`Unknown AI provider template: ${templateId}`);
  }
  const existingSet = new Set(existingIds);
  if (!existingSet.has(template.defaultId)) {
    return templateToProfile(template);
  }
  let suffix = 2;
  let candidate = `${template.defaultId}-${suffix}`;
  while (existingSet.has(candidate)) {
    suffix += 1;
    candidate = `${template.defaultId}-${suffix}`;
  }
  const upperSlug = candidate.toUpperCase().replace(/[^A-Z0-9_]/g, "_");
  return templateToProfile(
    template,
    candidate,
    `AI_PROVIDER_KEY_${upperSlug}`,
  );
}

/**
 * Creates a fresh custom OpenAI-compatible provider with a unique `custom-N` slug and starter model.
 */
export function createCustomProvider(
  existingIds: readonly string[],
  displayName?: string,
): AiProviderProfile {
  const existingSet = new Set(existingIds);
  let index = 1;
  let id = `custom-${index}`;
  while (existingSet.has(id)) {
    index += 1;
    id = `custom-${index}`;
  }
  const trimmedName = displayName?.trim();
  const openaiCore = AI_PROVIDER_TEMPLATES.find(
    (tpl) => tpl.templateId === "openai",
  );
  const starterModel = openaiCore
    ? cloneModelEntry(openaiCore.models[0])
    : {
        id: "gpt-4o-mini",
        displayName: "GPT-4o mini",
        contextWindow: 128_000,
        maxOutputTokens: 16_384,
        inputs: { text: true, image: true },
        reasoningEnabled: false,
        reasoningLevels: [],
      };

  return {
    id,
    displayName: trimmedName || `Custom Provider ${index}`,
    protocol: "openai_compatible",
    baseUrl: null,
    secretKeyName: `AI_PROVIDER_KEY_CUSTOM_${index}`,
    retryPolicy: "default_transient",
    templateId: null,
    models: [starterModel],
  };
}

/**
 * Restores default models for a provider from its template, or a single starter model for its protocol.
 */
export function restoreDefaultModelsForProvider(
  profile: AiProviderProfile,
): AiModelEntry[] {
  if (profile.templateId) {
    const tpl = AI_PROVIDER_TEMPLATES.find(
      (item) => item.templateId === profile.templateId,
    );
    if (tpl) {
      return tpl.models.map(cloneModelEntry);
    }
  }
  const protocolCore = AI_PROVIDER_TEMPLATES.find(
    (item) => item.protocol === profile.protocol,
  );
  if (protocolCore && protocolCore.models[0]) {
    return [cloneModelEntry(protocolCore.models[0])];
  }
  return [];
}

/**
 * Merges fetched models into an existing model list: preserves existing entries (and all customized
 * fields) in order, and appends newly selected models with sensible defaults.
 */
export function mergeFetchedModels(
  existing: readonly AiModelEntry[],
  selected: readonly FetchedModelInfo[],
): AiModelEntry[] {
  const result = existing.map(cloneModelEntry);
  const seenIds = new Set(result.map((m) => m.id));

  for (const item of selected) {
    const id = item.id.trim();
    if (!id || seenIds.has(id)) {
      continue;
    }
    seenIds.add(id);
    result.push({
      id,
      displayName: item.displayName.trim() || id,
      contextWindow: null,
      maxOutputTokens: null,
      inputs: { text: true, image: true },
      reasoningEnabled: false,
      reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
    });
  }

  return result;
}

/**
 * Pure immutable array reorder; returns the original array reference for equal or out-of-range indices.
 */
export function reorderModels(
  models: readonly AiModelEntry[],
  fromIndex: number,
  toIndex: number,
): AiModelEntry[] {
  if (
    !Number.isInteger(fromIndex) ||
    !Number.isInteger(toIndex) ||
    fromIndex === toIndex ||
    fromIndex < 0 ||
    toIndex < 0 ||
    fromIndex >= models.length ||
    toIndex >= models.length
  ) {
    return models as AiModelEntry[];
  }
  const next = [...models];
  const [moved] = next.splice(fromIndex, 1);
  next.splice(toIndex, 0, moved);
  return next;
}

/**
 * Mirrors `kiln_core::settings::AiConfig::is_valid_provider_secret_key_for_delete`.
 */
export function isDeletableProviderSecretKey(key: string): boolean {
  return key.length <= 96 && DELETABLE_PROVIDER_KEY_RE.test(key);
}

/**
 * Builds a normalized `AiConfig` update payload with legacy flat fields synced from the active selection.
 */
export function buildAiConfigUpdate(
  providers: readonly AiProviderProfile[],
  activeProviderId: string,
  activeModelId: string,
  activeReasoningLevel: string | null,
): NormalizedAiConfig {
  return normalizeAiConfigForUi({
    provider: "openai_compatible",
    model: "",
    baseUrl: null,
    activeProviderId,
    activeModelId,
    activeReasoningLevel,
    providers: providers.map(cloneProviderProfile),
  });
}
