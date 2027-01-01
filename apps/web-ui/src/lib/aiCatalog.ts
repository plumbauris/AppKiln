import { AI_PROVIDER_SECRET_KEYS } from "./fictilApi";
import type {
  AiConfig,
  AiModelEntry,
  AiProviderKind,
  AiProviderProfile,
  AiReasoningLevelOption,
  AiRetryPolicy,
  FetchedModelInfo,
  NormalizedAiConfig,
} from "./fictilApi";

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
    ...(profile.cliPath ? { cliPath: profile.cliPath } : {}),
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
    models: [],
  },
  {
    templateId: "anthropic",
    defaultId: "anthropic",
    displayName: "Anthropic",
    protocol: "anthropic",
    baseUrl: null,
    secretKeyName: "ANTHROPIC_API_KEY",
    models: [],
  },
  {
    templateId: "gemini",
    defaultId: "gemini",
    displayName: "Google Gemini",
    protocol: "gemini",
    baseUrl: null,
    secretKeyName: "GEMINI_API_KEY",
    models: [],
  },
  {
    templateId: "deepseek",
    defaultId: "deepseek",
    displayName: "DeepSeek",
    protocol: "openai_compatible",
    baseUrl: "https://api.deepseek.com/v1",
    secretKeyName: "AI_PROVIDER_KEY_DEEPSEEK",
    models: [],
  },
  {
    templateId: "openrouter",
    defaultId: "openrouter",
    displayName: "OpenRouter",
    protocol: "openai_compatible",
    baseUrl: "https://openrouter.ai/api/v1",
    secretKeyName: "AI_PROVIDER_KEY_OPENROUTER",
    models: [],
  },
  {
    templateId: "siliconflow",
    defaultId: "siliconflow",
    displayName: "SiliconFlow",
    protocol: "openai_compatible",
    baseUrl: "https://api.siliconflow.cn/v1",
    secretKeyName: "AI_PROVIDER_KEY_SILICONFLOW",
    models: [],
  },
  {
    templateId: "ollama",
    defaultId: "ollama",
    displayName: "Ollama",
    protocol: "openai_compatible",
    baseUrl: "http://127.0.0.1:11434/v1",
    secretKeyName: "AI_PROVIDER_KEY_OLLAMA",
    models: [],
  },
] as const;

export const AI_LOCAL_CLI_TEMPLATES: readonly AiProviderTemplate[] = [
  {
    templateId: "claude-cli",
    defaultId: "claude-cli",
    displayName: "Claude Code CLI",
    protocol: "claude_cli",
    baseUrl: null,
    secretKeyName: "CLAUDE_CLI_AUTH",
    models: [],
  },
  {
    templateId: "codex-cli",
    defaultId: "codex-cli",
    displayName: "OpenAI Codex CLI",
    protocol: "codex_cli",
    baseUrl: null,
    secretKeyName: "CODEX_CLI_AUTH",
    models: [],
  },
  {
    templateId: "gemini-cli",
    defaultId: "gemini-cli",
    displayName: "Google Gemini CLI",
    protocol: "gemini_cli",
    baseUrl: null,
    secretKeyName: "GEMINI_CLI_AUTH",
    models: [],
  },
] as const;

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
    case "claude_cli":
      return "claude-cli";
    case "codex_cli":
      return "codex-cli";
    case "gemini_cli":
      return "gemini-cli";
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

function blankProviderForProtocol(protocol: AiProviderKind): AiProviderProfile {
  const id = defaultProviderIdForProtocol(protocol);
  const tpl = [...AI_PROVIDER_TEMPLATES, ...AI_LOCAL_CLI_TEMPLATES].find(
    (item) => item.templateId === id,
  );
  if (tpl) {
    return templateToProfile(tpl);
  }
  return {
    id,
    displayName: id,
    protocol,
    baseUrl: null,
    secretKeyName: AI_PROVIDER_SECRET_KEYS[protocol],
    retryPolicy: "default_transient",
    templateId: id,
    models: [],
  };
}

/**
 * Mirrors `fictil_core::settings::AiConfig::normalize_in_place` for UI rendering and editing.
 */
export function normalizeAiConfigForUi(
  ai: AiConfig | undefined,
): NormalizedAiConfig {
  if (!ai) {
    return {
      provider: "openai_compatible",
      model: "",
      baseUrl: null,
      activeProviderId: "",
      activeModelId: "",
      activeReasoningLevel: null,
      providers: [],
    };
  }

  const protocolFallback = ai.provider ?? "openai_compatible";
  let providers: AiProviderProfile[];
  let initialActiveProviderId = (ai.activeProviderId ?? "").trim();
  let initialActiveModelId = (ai.activeModelId ?? "").trim();
  const flatModel = (ai.model ?? "").trim();
  const flatBaseUrl = cleanOptionalString(ai.baseUrl);

  if (!ai.providers || ai.providers.length === 0) {
    const shouldUpgradeLegacy =
      !initialActiveProviderId &&
      !initialActiveModelId &&
      (Boolean(flatModel) || Boolean(flatBaseUrl));

    if (!shouldUpgradeLegacy) {
      return {
        provider: protocolFallback,
        model: "",
        baseUrl: null,
        activeProviderId: "",
        activeModelId: "",
        activeReasoningLevel: null,
        providers: [],
      };
    }

    const target = blankProviderForProtocol(protocolFallback);
    target.baseUrl = flatBaseUrl;
    if (flatModel) {
      target.models.push({
        id: flatModel,
        displayName: flatModel,
        contextWindow: null,
        maxOutputTokens: null,
        inputs: { text: true, image: true },
        reasoningEnabled: false,
        reasoningLevels: [],
      });
      initialActiveModelId = flatModel;
    } else {
      initialActiveModelId = "";
    }
    initialActiveProviderId = target.id;
    providers = [target];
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
      const cliPath = cleanOptionalString(raw.cliPath);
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

      return {
        id,
        displayName,
        protocol,
        baseUrl,
        ...(cliPath ? { cliPath } : {}),
        secretKeyName,
        retryPolicy,
        templateId,
        models,
      };
    });
  }

  const activeProvider =
    providers.find((p) => p.id === initialActiveProviderId) ??
    providers.find((p) => p.protocol === protocolFallback) ??
    providers[0];

  const activeModel =
    activeProvider.models.find((m) => m.id === initialActiveModelId) ??
    activeProvider.models.find((m) => m.id === flatModel) ??
    activeProvider.models[0] ??
    null;

  const activeReasoningLevel = activeModel
    ? cleanOptionalString(ai.activeReasoningLevel)
    : null;

  return {
    provider: activeProvider.protocol,
    model: activeModel ? activeModel.id : "",
    baseUrl: activeProvider.baseUrl,
    activeProviderId: activeProvider.id,
    activeModelId: activeModel ? activeModel.id : "",
    activeReasoningLevel,
    providers,
  };
}

/**
 * Resolves the active provider profile, active model entry, and active reasoning level from `AiConfig`.
 */
export function resolveActiveAiSelection(ai: AiConfig | undefined): {
  provider: AiProviderProfile | null;
  model: AiModelEntry | null;
  reasoningLevel: string | null;
} {
  const normalized = normalizeAiConfigForUi(ai);
  if (normalized.providers.length === 0) {
    return {
      provider: null,
      model: null,
      reasoningLevel: null,
    };
  }
  const provider =
    normalized.providers.find((p) => p.id === normalized.activeProviderId) ??
    normalized.providers[0] ??
    null;
  const model = provider
    ? (provider.models.find((m) => m.id === normalized.activeModelId) ??
        provider.models[0] ??
        null)
    : null;
  return {
    provider,
    model,
    reasoningLevel: model ? normalized.activeReasoningLevel : null,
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
  const template = [...AI_PROVIDER_TEMPLATES, ...AI_LOCAL_CLI_TEMPLATES].find(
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
 * Creates a fresh custom OpenAI-compatible provider with a unique `custom-N` slug and zero models.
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

  return {
    id,
    displayName: trimmedName || `Custom Provider ${index}`,
    protocol: "openai_compatible",
    baseUrl: null,
    secretKeyName: `AI_PROVIDER_KEY_CUSTOM_${index}`,
    retryPolicy: "default_transient",
    templateId: null,
    models: [],
  };
}

/**
 * Toggles a fetched model in the catalog: appends a new entry if absent, or removes it if present,
 * preserving all untouched rows and their customizations.
 */
export function toggleFetchedModelInCatalog(
  existing: readonly AiModelEntry[],
  item: FetchedModelInfo,
): { models: AiModelEntry[]; added: boolean } {
  const id = item.id.trim();
  if (!id) {
    return { models: existing.map(cloneModelEntry), added: false };
  }
  if (existing.some((m) => m.id === id)) {
    return {
      models: existing.filter((m) => m.id !== id).map(cloneModelEntry),
      added: false,
    };
  }
  const next = existing.map(cloneModelEntry);
  next.push({
    id,
    displayName: item.displayName.trim() || id,
    contextWindow: null,
    maxOutputTokens: null,
    inputs: { text: true, image: true },
    reasoningEnabled: false,
    reasoningLevels: cloneReasoningLevels(DEFAULT_REASONING_LEVELS),
  });
  return { models: next, added: true };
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
 * Mirrors `fictil_core::settings::AiConfig::is_valid_provider_secret_key_for_delete`.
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
