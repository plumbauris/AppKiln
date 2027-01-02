import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import type { FormEvent, PointerEvent as ReactPointerEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CloseIcon,
  EyeIcon,
  GripIcon,
  PlusIcon,
  RefreshIcon,
  ShieldKeyIcon,
  TrashIcon,
} from "./Icons";
import {
  AI_LOCAL_CLI_TEMPLATES,
  AI_PROVIDER_TEMPLATES,
  AI_RETRY_POLICIES,
  DEFAULT_REASONING_LEVELS,
  buildAiConfigUpdate,
  createCustomProvider,
  createProviderFromTemplate,
  formatTokenCount,
  isDeletableProviderSecretKey,
  isOpenAiLoopbackUrl,
  normalizeAiConfigForUi,
  parseTokenCount,
  reorderModels,
  toggleFetchedModelInCatalog,
} from "../lib/aiCatalog";
import {
  AI_PROVIDER_DEFAULT_BASE_URLS,
  deleteSecret,
  detectLocalClis,
  extractErrorMessage,
  fetchProviderModels,
  isDesktopRuntime,
  isLocalCliProtocol,
  listSecretHints,
  listSecretKeys,
  saveByokSecret,
  saveSettings,
} from "../lib/fictilApi";
import type {
  AiConfig,
  AiModelEntry,
  AiProviderKind,
  AiProviderProfile,
  AiReasoningLevelOption,
  AiRetryPolicy,
  FetchedModelInfo,
  LocalCliStatus,
  Settings,
} from "../lib/fictilApi";

export interface AiProviderFormProps {
  settings: Settings;
  configuredKeys: readonly string[];
  onSettingsChange: (next: Settings) => void;
  onConfiguredKeysChange: (keys: string[]) => void;
  onSavingChange?: (saving: boolean) => void;
  onClose?: () => void;
  resetToken?: number;
}

interface UiModelEntry extends AiModelEntry {
  _uid: string;
  contextDraft: string;
  maxOutputDraft: string;
}

interface UiProviderProfile extends Omit<AiProviderProfile, "models"> {
  models: UiModelEntry[];
}

const PROTOCOLS: readonly AiProviderKind[] = [
  "openai_compatible",
  "anthropic",
  "gemini",
  "claude_cli",
  "codex_cli",
  "gemini_cli",
] as const;

const CONTEXT_MIN = 1024;
const CONTEXT_MAX = 100_000_000;
const OUTPUT_MIN = 64;
const OUTPUT_MAX = 2_000_000;
const SWITCH_ATTRS = { switch: "" } as Record<string, string>;

function hasControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) {
      return true;
    }
  }
  return false;
}

function isValidProviderBaseUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) {
    return true;
  }
  const schemeEnd = trimmed.indexOf("://");
  if (schemeEnd === -1) {
    return false;
  }
  const afterScheme = trimmed.slice(schemeEnd + 3);
  const authorityEnd = afterScheme.search(/[/?#]/);
  const authority =
    authorityEnd === -1 ? afterScheme : afterScheme.slice(0, authorityEnd);
  if (authority.includes("@")) {
    return false;
  }
  if (trimmed.includes("?") || trimmed.includes("#")) {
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
  if (!parsed.hostname) {
    return false;
  }
  if (parsed.username || parsed.password) {
    return false;
  }
  if (parsed.search || parsed.hash) {
    return false;
  }
  return true;
}

export function shouldAutoFetchModels(params: {
  hasDraftKey: boolean;
  hasSavedKey: boolean;
  protocol: AiProviderKind;
  baseUrl: string | null | undefined;
}): boolean {
  const { hasDraftKey, hasSavedKey, protocol, baseUrl } = params;
  if (isLocalCliProtocol(protocol)) {
    return true;
  }
  const trimmedBase = baseUrl?.trim() ?? "";
  if (trimmedBase.length > 0 && !isValidProviderBaseUrl(trimmedBase)) {
    return false;
  }
  return (
    hasDraftKey ||
    hasSavedKey ||
    isOpenAiLoopbackUrl(protocol, trimmedBase || null)
  );
}

function serializeAiConfigSnapshot(ai: AiConfig | undefined): string {
  return JSON.stringify(normalizeAiConfigForUi(ai));
}

function mergeSyncedUiProviders(
  prev: readonly UiProviderProfile[],
  syncedProviders: readonly AiProviderProfile[],
  makeUid: (prefix?: string) => string,
): UiProviderProfile[] {
  const prevById = new Map(prev.map((p) => [p.id, p]));
  return syncedProviders.map((syncedProfile) => {
    const oldProfile = prevById.get(syncedProfile.id);
    const oldByModelId = new Map(
      (oldProfile?.models ?? []).map((m) => [m.id.trim(), m]),
    );
    return {
      ...syncedProfile,
      models: syncedProfile.models.map((syncedModel) => ({
        ...syncedModel,
        _uid: oldByModelId.get(syncedModel.id)?._uid ?? makeUid("model"),
        contextDraft: formatTokenCount(syncedModel.contextWindow),
        maxOutputDraft: formatTokenCount(syncedModel.maxOutputTokens),
      })),
    };
  });
}

function findActiveModelUid(
  providers: readonly UiProviderProfile[],
  activeProviderId: string,
  activeModelId: string,
): string | null {
  const provider = providers.find((p) => p.id === activeProviderId);
  if (!provider) return null;
  const trimmedTarget = activeModelId.trim();
  if (!trimmedTarget) return provider.models[0]?._uid ?? null;
  return (
    provider.models.find((m) => m.id.trim() === trimmedTarget)?._uid ??
    provider.models[0]?._uid ??
    null
  );
}

function protocolShortBadge(protocol: AiProviderKind): string {
  switch (protocol) {
    case "openai_compatible":
      return "OpenAI";
    case "anthropic":
      return "Anthropic";
    case "gemini":
      return "Gemini";
    case "claude_cli":
      return "Claude CLI";
    case "codex_cli":
      return "Codex CLI";
    case "gemini_cli":
      return "Gemini CLI";
  }
}

function validateModelTokens(
  model: UiModelEntry,
  invalidTokenMsg: string,
  outputExceedsMsg: string,
): {
  contextWindow: number | null;
  maxOutputTokens: number | null;
  contextError: string | null;
  maxOutputError: string | null;
} {
  let contextWindow: number | null = null;
  let maxOutputTokens: number | null = null;
  let contextError: string | null = null;
  let maxOutputError: string | null = null;

  const rawContext = model.contextDraft.trim();
  if (rawContext.length > 0) {
    const parsed = parseTokenCount(rawContext);
    if (parsed === null || parsed < CONTEXT_MIN || parsed > CONTEXT_MAX) {
      contextError = `${invalidTokenMsg} (${CONTEXT_MIN}–${CONTEXT_MAX})`;
    } else {
      contextWindow = parsed;
    }
  }

  const rawOutput = model.maxOutputDraft.trim();
  if (rawOutput.length > 0) {
    const parsed = parseTokenCount(rawOutput);
    if (parsed === null || parsed < OUTPUT_MIN || parsed > OUTPUT_MAX) {
      maxOutputError = `${invalidTokenMsg} (${OUTPUT_MIN}–${OUTPUT_MAX})`;
    } else {
      maxOutputTokens = parsed;
    }
  }

  if (
    contextWindow !== null &&
    maxOutputTokens !== null &&
    maxOutputTokens > contextWindow
  ) {
    maxOutputError = outputExceedsMsg;
  }

  return { contextWindow, maxOutputTokens, contextError, maxOutputError };
}

function toPlainModel(model: UiModelEntry): AiModelEntry {
  const rawContext = model.contextDraft.trim();
  const rawOutput = model.maxOutputDraft.trim();
  return {
    id: model.id.trim(),
    displayName: model.displayName.trim() || model.id.trim(),
    contextWindow: rawContext ? parseTokenCount(rawContext) : null,
    maxOutputTokens: rawOutput ? parseTokenCount(rawOutput) : null,
    inputs: {
      text: Boolean(model.inputs.text),
      image: Boolean(model.inputs.image),
    },
    reasoningEnabled: Boolean(model.reasoningEnabled),
    reasoningLevels: model.reasoningLevels
      .map((opt) => ({
        level: opt.level.trim(),
        apiValue: opt.apiValue.trim(),
      }))
      .filter((opt) => opt.level.length > 0),
  };
}

function toPlainProviders(providers: readonly UiProviderProfile[]): AiProviderProfile[] {
  return providers.map((p) => {
    const cliPath = p.cliPath?.trim() ? p.cliPath.trim() : null;
    return {
      id: p.id,
      displayName: p.displayName.trim() || p.id,
      protocol: p.protocol,
      baseUrl: isLocalCliProtocol(p.protocol)
        ? null
        : p.baseUrl?.trim()
          ? p.baseUrl.trim()
          : null,
      ...(isLocalCliProtocol(p.protocol) && cliPath ? { cliPath } : {}),
      secretKeyName: p.secretKeyName,
      retryPolicy: p.retryPolicy,
      templateId: p.templateId,
      models: p.models.map(toPlainModel),
    };
  });
}

export function AiProviderForm({
  settings,
  configuredKeys,
  onSettingsChange,
  onConfiguredKeysChange,
  onSavingChange,
  onClose,
  resetToken = 0,
}: AiProviderFormProps) {
  const { t } = useTranslation();
  const isModal = Boolean(onClose);

  const uidCounterRef = useRef(0);
  const nextUid = useCallback((prefix = "m") => {
    uidCounterRef.current += 1;
    return `${prefix}-${uidCounterRef.current}`;
  }, []);

  const toUiModel = useCallback(
    (model: AiModelEntry): UiModelEntry => ({
      ...model,
      inputs: {
        text: Boolean(model.inputs?.text ?? true),
        image: Boolean(model.inputs?.image ?? true),
      },
      reasoningLevels: (model.reasoningLevels ?? []).map((opt) => ({
        level: opt.level,
        apiValue: opt.apiValue,
      })),
      _uid: nextUid("model"),
      contextDraft: formatTokenCount(model.contextWindow),
      maxOutputDraft: formatTokenCount(model.maxOutputTokens),
    }),
    [nextUid],
  );

  const buildInitialState = useCallback(
    (ai: AiConfig | undefined) => {
      const normalized = normalizeAiConfigForUi(ai);
      const uiProviders: UiProviderProfile[] = normalized.providers.map((p) => ({
        ...p,
        models: p.models.map(toUiModel),
      }));
      const activeModelUid = findActiveModelUid(
        uiProviders,
        normalized.activeProviderId,
        normalized.activeModelId,
      );
      return {
        providers: uiProviders,
        activeProviderId: normalized.activeProviderId,
        activeModelId: normalized.activeModelId,
        activeModelUid,
        activeReasoningLevel: normalized.activeReasoningLevel,
        selectedProviderId: null as string | null,
      };
    },
    [toUiModel],
  );

  const [initialState] = useState(() => buildInitialState(settings.ai));
  const [providers, setProviders] = useState<UiProviderProfile[]>(initialState.providers);
  const [activeProviderId, setActiveProviderId] = useState(initialState.activeProviderId);
  const [activeModelId, setActiveModelId] = useState(initialState.activeModelId);
  const [activeModelUid, setActiveModelUid] = useState<string | null>(
    initialState.activeModelUid,
  );
  const [activeReasoningLevel, setActiveReasoningLevel] = useState<string | null>(
    initialState.activeReasoningLevel,
  );
  const [selectedProviderId, setSelectedProviderId] = useState<string | null>(
    initialState.selectedProviderId,
  );
  const [hasUnsavedChanges, setHasUnsavedChanges] = useState(false);

  const [keyDrafts, setKeyDrafts] = useState<Record<string, string>>({});
  const [showKey, setShowKey] = useState(false);
  const [secretHints, setSecretHints] = useState<Record<string, string>>({});

  const [customSettingsOpen, setCustomSettingsOpen] = useState<Record<string, boolean>>({});
  const [expandedModelUids, setExpandedModelUids] = useState<Record<string, boolean>>({});

  const [addMenuOpen, setAddMenuOpen] = useState(false);
  const [confirmDeleteProviderId, setConfirmDeleteProviderId] = useState<string | null>(null);

  const [fetchingModels, setFetchingModels] = useState(false);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [fetchPanelProviderId, setFetchPanelProviderId] = useState<string | null>(null);
  const [fetchedModels, setFetchedModels] = useState<FetchedModelInfo[]>([]);
  const [fetchSearch, setFetchSearch] = useState("");
  const [localCliStatuses, setLocalCliStatuses] = useState<
    Partial<Record<AiProviderKind, LocalCliStatus>>
  >({});
  const [detectingClis, setDetectingClis] = useState(false);

  const [draggedModelUid, setDraggedModelUid] = useState<string | null>(null);
  const [reorderAnnouncement, setReorderAnnouncement] = useState("");

  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedMsg, setSavedMsg] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const savingRef = useRef(false);
  const hintsSeqRef = useRef(0);
  const cliDetectSeqRef = useRef(0);
  const fetchSeqRef = useRef(0);
  const autoFetchTimerRef = useRef<number | null>(null);
  const lastAutoFetchSigRef = useRef<string>("");
  const inFlightFetchSigRef = useRef<string>("");
  const userEditedFetchInputRef = useRef<string | null>(null);
  const pendingDeletedSecretKeysRef = useRef<Set<string>>(new Set());
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const addMenuRef = useRef<HTMLDivElement | null>(null);
  const addBtnRef = useRef<HTMLButtonElement | null>(null);
  const dragHandleRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const modelRowRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const pointerDragCleanupRef = useRef<(() => void) | null>(null);
  const lastResetTokenRef = useRef(resetToken);
  const isDirtyRef = useRef(false);
  const lastSyncedAiSnapshotRef = useRef<string>(
    serializeAiConfigSnapshot(settings.ai),
  );
  const providersRef = useRef(providers);
  providersRef.current = providers;
  const settingsAiRef = useRef(settings.ai);
  settingsAiRef.current = settings.ai;
  const onSavingChangeRef = useRef(onSavingChange);
  onSavingChangeRef.current = onSavingChange;

  const formId = useId();
  const activeModelSelectId = `${formId}-active-model-quick`;
  const apiKeyId = `${formId}-api-key`;
  const cliPathId = `${formId}-cli-path`;
  const cliPathHelpId = `${formId}-cli-path-help`;
  const displayNameId = `${formId}-display-name`;
  const protocolId = `${formId}-protocol`;
  const baseUrlId = `${formId}-base-url`;
  const retryPolicyId = `${formId}-retry-policy`;
  const customPanelId = `${formId}-custom-panel`;
  const reasoningDatalistId = `${formId}-reasoning-levels`;
  const fetchSearchId = `${formId}-fetch-search`;

  const loadLocalClis = useCallback(
    (customOverrides?: Partial<Record<AiProviderKind, string>>) => {
      if (!isDesktopRuntime()) {
        return;
      }
      const seq = ++cliDetectSeqRef.current;
      setDetectingClis(true);
      void detectLocalClis(customOverrides)
        .then((items) => {
          if (!mountedRef.current || seq !== cliDetectSeqRef.current) return;
          const map: Partial<Record<AiProviderKind, LocalCliStatus>> = {};
          for (const item of Array.isArray(items) ? items : []) {
            map[item.protocol] = item;
          }
          setLocalCliStatuses(map);
        })
        .catch(() => {
          // Keep last known statuses if daemon probe fails temporarily.
        })
        .finally(() => {
          if (mountedRef.current && seq === cliDetectSeqRef.current) {
            setDetectingClis(false);
          }
        });
    },
    [],
  );

  const loadSecretHints = useCallback(() => {
    if (!isDesktopRuntime()) {
      return;
    }
    const seq = ++hintsSeqRef.current;
    void listSecretHints()
      .then((hints) => {
        if (mountedRef.current && seq === hintsSeqRef.current && hints && typeof hints === "object") {
          setSecretHints(hints);
        }
      })
      .catch(() => {
        if (mountedRef.current && seq === hintsSeqRef.current) {
          setSecretHints({});
        }
      });
  }, []);

  const clearAutoFetchTimer = useCallback(() => {
    if (autoFetchTimerRef.current !== null) {
      window.clearTimeout(autoFetchTimerRef.current);
      autoFetchTimerRef.current = null;
    }
  }, []);

  const executeFetchModels = useCallback(
    async (params: {
      providerId: string;
      protocol: AiProviderKind;
      baseUrl: string | null;
      cliPath?: string | null;
      secretKeyName: string;
      draftKey: string;
      sig: string;
      clearErrorsOnStart: boolean;
    }) => {
      const seq = ++fetchSeqRef.current;
      inFlightFetchSigRef.current = params.sig;
      setFetchingModels(true);
      setFetchError(null);
      setFetchPanelProviderId(params.providerId);
      if (params.clearErrorsOnStart) {
        setError(null);
        setSavedMsg(null);
      }
      try {
        const result = await fetchProviderModels({
          protocol: params.protocol,
          baseUrl: params.baseUrl,
          cliPath: params.cliPath ?? null,
          secretKeyName: params.secretKeyName,
          apiKeyOverride: params.draftKey.length > 0 ? params.draftKey : null,
        });
        if (!mountedRef.current || seq !== fetchSeqRef.current) return;
        setFetchedModels(Array.isArray(result) ? result : []);
        setFetchPanelProviderId(params.providerId);
        setFetchSearch("");
      } catch (err) {
        if (!mountedRef.current || seq !== fetchSeqRef.current) return;
        setFetchedModels([]);
        setFetchError(extractErrorMessage(err));
        setFetchPanelProviderId(params.providerId);
      } finally {
        if (mountedRef.current && seq === fetchSeqRef.current) {
          inFlightFetchSigRef.current = "";
          setFetchingModels(false);
        }
      }
    },
    [],
  );

  useEffect(() => {
    mountedRef.current = true;
    loadSecretHints();
    loadLocalClis();
    return () => {
      mountedRef.current = false;
      hintsSeqRef.current += 1;
      cliDetectSeqRef.current += 1;
      fetchSeqRef.current += 1;
      clearAutoFetchTimer();
      lastAutoFetchSigRef.current = "";
      inFlightFetchSigRef.current = "";
      userEditedFetchInputRef.current = null;
      pointerDragCleanupRef.current?.();
      pointerDragCleanupRef.current = null;
      onSavingChangeRef.current?.(false);
    };
  }, [loadSecretHints, loadLocalClis, clearAutoFetchTimer]);

  // Dismiss the "+ Add provider" panel on outside click or Escape (without closing parent modal).
  useEffect(() => {
    if (!addMenuOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      if (
        addMenuRef.current &&
        event.target instanceof Node &&
        !addMenuRef.current.contains(event.target)
      ) {
        setAddMenuOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setAddMenuOpen(false);
        addBtnRef.current?.focus();
      }
    };
    document.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [addMenuOpen]);

  // Reset local form state cleanly when modal reopens (`resetToken` increments).
  useEffect(() => {
    if (lastResetTokenRef.current === resetToken) {
      return;
    }
    lastResetTokenRef.current = resetToken;
    isDirtyRef.current = false;
    setHasUnsavedChanges(false);
    lastSyncedAiSnapshotRef.current = serializeAiConfigSnapshot(
      settingsAiRef.current,
    );
    if (bodyRef.current) {
      bodyRef.current.scrollTop = 0;
    }
    clearAutoFetchTimer();
    lastAutoFetchSigRef.current = "";
    inFlightFetchSigRef.current = "";
    userEditedFetchInputRef.current = null;
    fetchSeqRef.current += 1;
    pendingDeletedSecretKeysRef.current.clear();
    const fresh = buildInitialState(settingsAiRef.current);
    setProviders(fresh.providers);
    setActiveProviderId(fresh.activeProviderId);
    setActiveModelId(fresh.activeModelId);
    setActiveModelUid(fresh.activeModelUid);
    setActiveReasoningLevel(fresh.activeReasoningLevel);
    setSelectedProviderId(fresh.selectedProviderId);
    setKeyDrafts({});
    setShowKey(false);
    setCustomSettingsOpen({});
    setExpandedModelUids({});
    setAddMenuOpen(false);
    setConfirmDeleteProviderId(null);
    setFetchingModels(false);
    setFetchError(null);
    setFetchPanelProviderId(null);
    setFetchedModels([]);
    setFetchSearch("");
    pointerDragCleanupRef.current?.();
    setDraggedModelUid(null);
    setReorderAnnouncement("");
    setError(null);
    setSavedMsg(null);
    loadSecretHints();
    loadLocalClis();
  }, [resetToken, buildInitialState, loadSecretHints, loadLocalClis, clearAutoFetchTimer]);

  // Keep form synced with external `settings.ai` updates (e.g. Companion model switcher)
  // whenever the user does not have unsaved local edits.
  useEffect(() => {
    const nextSnapshot = serializeAiConfigSnapshot(settings.ai);
    if (nextSnapshot === lastSyncedAiSnapshotRef.current) {
      return;
    }
    if (isDirtyRef.current) {
      return;
    }
    lastSyncedAiSnapshotRef.current = nextSnapshot;
    const synced = normalizeAiConfigForUi(settings.ai);
    const mergedProviders = mergeSyncedUiProviders(
      providersRef.current,
      synced.providers,
      nextUid,
    );
    setProviders(mergedProviders);
    setActiveProviderId(synced.activeProviderId);
    setActiveModelId(synced.activeModelId);
    setActiveModelUid(
      findActiveModelUid(
        mergedProviders,
        synced.activeProviderId,
        synced.activeModelId,
      ),
    );
    setActiveReasoningLevel(synced.activeReasoningLevel);
    setSelectedProviderId((prev) =>
      prev && synced.providers.some((p) => p.id === prev) ? prev : null,
    );
    setConfirmDeleteProviderId((prev) =>
      prev && synced.providers.some((p) => p.id === prev) ? prev : null,
    );
    setError(null);
    setSavedMsg(null);
  }, [settings.ai, nextUid]);

  const selectedProvider = selectedProviderId
    ? (providers.find((p) => p.id === selectedProviderId) ?? null)
    : null;
  const activeProvider =
    providers.find((p) => p.id === activeProviderId) ?? providers[0] ?? null;

  const selectedSecretKey = selectedProvider?.secretKeyName ?? "OPENAI_API_KEY";
  const selectedDraftKey = keyDrafts[selectedSecretKey] ?? "";
  const selectedKeyConfigured = configuredKeys.includes(selectedSecretKey);
  const selectedKeyHint = secretHints[selectedSecretKey] ?? "";
  const selectedIsLocalCli = selectedProvider
    ? isLocalCliProtocol(selectedProvider.protocol)
    : false;
  const selectedCliStatus = selectedProvider && selectedIsLocalCli
    ? localCliStatuses[selectedProvider.protocol] ?? null
    : null;
  const selectedIsLoopback = selectedProvider
    ? isOpenAiLoopbackUrl(selectedProvider.protocol, selectedProvider.baseUrl)
    : false;
  const selectedBaseUrlInvalid = selectedProvider && !selectedIsLocalCli
    ? !isValidProviderBaseUrl(selectedProvider.baseUrl ?? "")
    : false;
  const isCustomOpen = selectedProvider
    ? Boolean(customSettingsOpen[selectedProvider.id])
    : false;

  const autoFetchProviderId = selectedProvider?.id ?? "";
  const autoFetchProtocol = selectedProvider?.protocol ?? "openai_compatible";
  const autoFetchBaseUrl = (selectedProvider?.baseUrl ?? "").trim();
  const autoFetchCliPath = (selectedProvider?.cliPath ?? "").trim();
  const autoFetchDraftKey = selectedDraftKey.trim();
  const autoFetchHasSavedKey = selectedKeyConfigured;
  const autoFetchModelCount = selectedProvider?.models.length ?? 0;

  const autoFetchEligible = Boolean(
    selectedProvider &&
      shouldAutoFetchModels({
        hasDraftKey: autoFetchDraftKey.length > 0,
        hasSavedKey: autoFetchHasSavedKey,
        protocol: autoFetchProtocol,
        baseUrl: autoFetchBaseUrl || null,
      }),
  );

  const autoFetchSig = selectedProvider
    ? `${autoFetchProviderId}|${autoFetchProtocol}|${autoFetchBaseUrl}|${autoFetchCliPath}|${autoFetchDraftKey}|${autoFetchHasSavedKey ? "1" : "0"}`
    : "";

  useEffect(() => {
    if (!isDesktopRuntime() || !autoFetchProviderId || savingRef.current) {
      clearAutoFetchTimer();
      return;
    }

    if (!autoFetchEligible) {
      clearAutoFetchTimer();
      if (
        inFlightFetchSigRef.current &&
        inFlightFetchSigRef.current !== autoFetchSig
      ) {
        fetchSeqRef.current += 1;
        inFlightFetchSigRef.current = "";
        setFetchingModels(false);
      }
      return;
    }

    if (autoFetchSig === lastAutoFetchSigRef.current) {
      return;
    }

    const shouldTrigger =
      autoFetchDraftKey.length > 0 ||
      userEditedFetchInputRef.current === autoFetchProviderId ||
      autoFetchModelCount === 0;

    if (!shouldTrigger) {
      clearAutoFetchTimer();
      return;
    }

    clearAutoFetchTimer();
    if (
      inFlightFetchSigRef.current &&
      inFlightFetchSigRef.current !== autoFetchSig
    ) {
      fetchSeqRef.current += 1;
      inFlightFetchSigRef.current = "";
      setFetchingModels(false);
    }

    const reqProviderId = autoFetchProviderId;
    const reqProtocol = autoFetchProtocol;
    const reqBaseUrl = autoFetchBaseUrl || null;
    const reqCliPath = autoFetchCliPath || null;
    const reqSecretKeyName = selectedSecretKey;
    const reqDraftKey = autoFetchDraftKey;
    const reqSig = autoFetchSig;

    autoFetchTimerRef.current = window.setTimeout(() => {
      autoFetchTimerRef.current = null;
      if (!mountedRef.current || savingRef.current) return;
      lastAutoFetchSigRef.current = reqSig;
      void executeFetchModels({
        providerId: reqProviderId,
        protocol: reqProtocol,
        baseUrl: reqBaseUrl,
        cliPath: reqCliPath,
        secretKeyName: reqSecretKeyName,
        draftKey: reqDraftKey,
        sig: reqSig,
        clearErrorsOnStart: false,
      });
    }, 600);

    return () => {
      clearAutoFetchTimer();
    };
  }, [
    autoFetchProviderId,
    autoFetchProtocol,
    autoFetchBaseUrl,
    autoFetchCliPath,
    autoFetchDraftKey,
    autoFetchHasSavedKey,
    autoFetchModelCount,
    autoFetchEligible,
    autoFetchSig,
    selectedSecretKey,
    clearAutoFetchTimer,
    executeFetchModels,
  ]);

  const duplicateModelIdsForSelected = useMemo(() => {
    const counts = new Map<string, number>();
    if (!selectedProvider) return new Set<string>();
    for (const m of selectedProvider.models) {
      const id = m.id.trim();
      if (!id) continue;
      counts.set(id, (counts.get(id) ?? 0) + 1);
    }
    const dups = new Set<string>();
    for (const [id, count] of counts) {
      if (count > 1) dups.add(id);
    }
    return dups;
  }, [selectedProvider]);

  const existingModelIdSet = useMemo(
    () => new Set((selectedProvider?.models ?? []).map((m) => m.id.trim()).filter(Boolean)),
    [selectedProvider],
  );

  const filteredFetchedModels = useMemo(() => {
    const q = fetchSearch.trim().toLowerCase();
    if (!q) return fetchedModels;
    return fetchedModels.filter(
      (item) =>
        item.id.toLowerCase().includes(q) ||
        item.displayName.toLowerCase().includes(q),
    );
  }, [fetchedModels, fetchSearch]);

  function clearFeedback() {
    setError(null);
    setSavedMsg(null);
  }

  function markDirty() {
    isDirtyRef.current = true;
    setHasUnsavedChanges(true);
    clearFeedback();
  }

  function updateProvider(
    providerId: string,
    updater: (profile: UiProviderProfile) => UiProviderProfile,
  ) {
    setProviders((prev) =>
      prev.map((p) => (p.id === providerId ? updater(p) : p)),
    );
  }

  function updateModel(
    providerId: string,
    modelUid: string,
    updater: (model: UiModelEntry) => UiModelEntry,
  ) {
    updateProvider(providerId, (p) => ({
      ...p,
      models: p.models.map((m) => (m._uid === modelUid ? updater(m) : m)),
    }));
  }

  function resetFetchState() {
    clearAutoFetchTimer();
    lastAutoFetchSigRef.current = "";
    inFlightFetchSigRef.current = "";
    userEditedFetchInputRef.current = null;
    fetchSeqRef.current += 1;
    setFetchingModels(false);
    setFetchError(null);
    setFetchPanelProviderId(null);
    setFetchedModels([]);
    setFetchSearch("");
  }

  function handleToggleExpandProvider(providerId: string) {
    setSelectedProviderId((prev) => (prev === providerId ? null : providerId));
    setShowKey(false);
    setConfirmDeleteProviderId(null);
    resetFetchState();
    pointerDragCleanupRef.current?.();
    setDraggedModelUid(null);
    clearFeedback();
  }

  function handleAddFromTemplate(templateId: string) {
    const existingIds = providers.map((p) => p.id);
    const created = createProviderFromTemplate(templateId, existingIds);
    const uiProfile: UiProviderProfile = {
      ...created,
      models: created.models.map(toUiModel),
    };
    setProviders((prev) => [...prev, uiProfile]);
    setSelectedProviderId(uiProfile.id);
    if (providers.length === 0 || !activeProviderId) {
      setActiveProviderId(uiProfile.id);
      setActiveModelId("");
      setActiveModelUid(null);
      setActiveReasoningLevel(null);
    }
    setAddMenuOpen(false);
    setShowKey(false);
    setConfirmDeleteProviderId(null);
    resetFetchState();
    markDirty();
  }

  function handleAddCustomProvider() {
    const existingIds = providers.map((p) => p.id);
    const created = createCustomProvider(existingIds, t("aiSettings.customProvider"));
    const uiProfile: UiProviderProfile = {
      ...created,
      models: created.models.map(toUiModel),
    };
    setProviders((prev) => [...prev, uiProfile]);
    setSelectedProviderId(uiProfile.id);
    if (providers.length === 0 || !activeProviderId) {
      setActiveProviderId(uiProfile.id);
      setActiveModelId("");
      setActiveModelUid(null);
      setActiveReasoningLevel(null);
    }
    setCustomSettingsOpen((prev) => ({ ...prev, [uiProfile.id]: true }));
    setAddMenuOpen(false);
    setShowKey(false);
    setConfirmDeleteProviderId(null);
    resetFetchState();
    markDirty();
  }

  function handleSetActiveProvider(provider: UiProviderProfile) {
    setActiveProviderId(provider.id);
    const firstModel = provider.models[0];
    setActiveModelId(firstModel?.id.trim() ?? "");
    setActiveModelUid(firstModel?._uid ?? null);
    setActiveReasoningLevel(null);
    markDirty();
  }

  function handleConfirmDeleteProvider(target: UiProviderProfile) {
    const remaining = providers.filter((p) => p.id !== target.id);
    const fallback = remaining[0];
    const deletingSelected = selectedProvider?.id === target.id;
    setProviders(remaining);
    setConfirmDeleteProviderId(null);

    // Queue deletable secret keys ONLY — never call deleteSecret before saveSettings succeeds!
    if (isDeletableProviderSecretKey(target.secretKeyName)) {
      pendingDeletedSecretKeysRef.current.add(target.secretKeyName);
    }

    const stillReferenced = remaining.some(
      (p) => p.secretKeyName === target.secretKeyName,
    );
    if (!stillReferenced) {
      setKeyDrafts((prev) => {
        if (!(target.secretKeyName in prev)) return prev;
        const next = { ...prev };
        delete next[target.secretKeyName];
        return next;
      });
    }

    if (
      remaining.length === 0 ||
      deletingSelected ||
      fetchPanelProviderId === target.id
    ) {
      resetFetchState();
    }

    if (remaining.length === 0) {
      setSelectedProviderId(null);
      setActiveProviderId("");
      setActiveModelId("");
      setActiveModelUid(null);
      setActiveReasoningLevel(null);
      setShowKey(false);
    } else {
      if (deletingSelected) {
        setSelectedProviderId(null);
        setShowKey(false);
      }
      if (activeProviderId === target.id && fallback) {
        setActiveProviderId(fallback.id);
        const firstModel = fallback.models[0];
        setActiveModelId(firstModel?.id.trim() ?? "");
        setActiveModelUid(firstModel?._uid ?? null);
        setActiveReasoningLevel(null);
      }
    }
    markDirty();
  }

  async function handleFetchModels() {
    if (!selectedProvider || fetchingModels) return;
    clearAutoFetchTimer();
    const baseUrl = selectedProvider.baseUrl?.trim() || null;
    const cliPath = selectedProvider.cliPath?.trim() || null;
    const draftKey = (keyDrafts[selectedProvider.secretKeyName] ?? "").trim();
    const hasSavedKey = configuredKeys.includes(selectedProvider.secretKeyName);
    const sig = `${selectedProvider.id}|${selectedProvider.protocol}|${baseUrl ?? ""}|${cliPath ?? ""}|${draftKey}|${hasSavedKey ? "1" : "0"}`;
    lastAutoFetchSigRef.current = sig;
    await executeFetchModels({
      providerId: selectedProvider.id,
      protocol: selectedProvider.protocol,
      baseUrl,
      cliPath,
      secretKeyName: selectedProvider.secretKeyName,
      draftKey,
      sig,
      clearErrorsOnStart: true,
    });
  }

  function handleToggleFetchedModel(item: FetchedModelInfo) {
    if (!selectedProvider) return;
    const targetId = item.id.trim();
    if (!targetId) return;

    const currentProvider =
      providersRef.current.find((p) => p.id === selectedProvider.id) ??
      selectedProvider;
    const existingPlain = currentProvider.models.map(toPlainModel);
    const { models: toggledPlain, added } = toggleFetchedModelInCatalog(
      existingPlain,
      item,
    );

    if (added) {
      const addedPlain = toggledPlain.find((m) => m.id === targetId);
      if (!addedPlain) return;
      const adjustedPlain: AiModelEntry =
        currentProvider.protocol === "gemini_cli"
          ? {
              ...addedPlain,
              inputs: { text: true, image: false },
            }
          : addedPlain;
      const addedUi = toUiModel(adjustedPlain);
      updateProvider(currentProvider.id, (p) => ({
        ...p,
        models: [...p.models, addedUi],
      }));
      if (currentProvider.id === activeProviderId && !activeModelId.trim()) {
        setActiveModelId(addedPlain.id);
        setActiveModelUid(addedUi._uid);
      }
    } else {
      const removedModels = currentProvider.models.filter(
        (m) => m.id.trim() === targetId,
      );
      const remaining = currentProvider.models.filter(
        (m) => m.id.trim() !== targetId,
      );
      updateProvider(currentProvider.id, (p) => ({
        ...p,
        models: remaining,
      }));
      if (removedModels.length > 0) {
        setExpandedModelUids((prev) => {
          let changed = false;
          const next = { ...prev };
          for (const m of removedModels) {
            if (m._uid in next) {
              delete next[m._uid];
              changed = true;
            }
          }
          return changed ? next : prev;
        });
      }
      const removedActive =
        currentProvider.id === activeProviderId &&
        removedModels.some(
          (m) =>
            m._uid === activeModelUid || m.id.trim() === activeModelId.trim(),
        );
      if (removedActive) {
        const nextActive = remaining[0];
        setActiveModelId(nextActive?.id.trim() ?? "");
        setActiveModelUid(nextActive?._uid ?? null);
        setActiveReasoningLevel(null);
      }
    }
    markDirty();
  }

  function handleAddModel() {
    if (!selectedProvider) return;
    const starter: UiModelEntry = {
      id: "",
      displayName: "",
      contextWindow: null,
      maxOutputTokens: null,
      inputs: { text: true, image: true },
      reasoningEnabled: false,
      reasoningLevels: [],
      _uid: nextUid("model"),
      contextDraft: "",
      maxOutputDraft: "",
    };
    updateProvider(selectedProvider.id, (p) => ({
      ...p,
      models: [...p.models, starter],
    }));
    if (selectedProvider.id === activeProviderId && !activeModelUid) {
      setActiveModelUid(starter._uid);
      setActiveModelId("");
    }
    setExpandedModelUids((prev) => ({ ...prev, [starter._uid]: true }));
    markDirty();
  }

  function handleDeleteModel(model: UiModelEntry) {
    if (!selectedProvider) return;
    const remaining = selectedProvider.models.filter((m) => m._uid !== model._uid);
    updateProvider(selectedProvider.id, (p) => ({
      ...p,
      models: remaining,
    }));
    setExpandedModelUids((prev) => {
      if (!(model._uid in prev)) return prev;
      const next = { ...prev };
      delete next[model._uid];
      return next;
    });
    if (
      activeProviderId === selectedProvider.id &&
      model._uid === activeModelUid
    ) {
      const nextActive = remaining[0];
      setActiveModelId(nextActive?.id.trim() ?? "");
      setActiveModelUid(nextActive?._uid ?? null);
      setActiveReasoningLevel(null);
    }
    markDirty();
  }

  function handleMoveModel(
    fromIndex: number,
    toIndex: number,
    keepFocusOnHandle = false,
  ) {
    if (!selectedProvider) return;
    if (
      fromIndex === toIndex ||
      fromIndex < 0 ||
      toIndex < 0 ||
      fromIndex >= selectedProvider.models.length ||
      toIndex >= selectedProvider.models.length
    ) {
      return;
    }
    const movedModel = selectedProvider.models[fromIndex];
    const reordered = reorderModels(
      selectedProvider.models,
      fromIndex,
      toIndex,
    ) as UiModelEntry[];
    updateProvider(selectedProvider.id, (p) => ({
      ...p,
      models: reordered,
    }));
    setReorderAnnouncement(
      `${movedModel.displayName || movedModel.id || t("aiSettings.catalogTitle")} -> ${toIndex + 1} / ${reordered.length}`,
    );
    if (keepFocusOnHandle) {
      queueMicrotask(() => {
        dragHandleRefs.current.get(movedModel._uid)?.focus();
      });
    }
    markDirty();
  }

  function handleDragHandlePointerDown(
    event: ReactPointerEvent<HTMLButtonElement>,
    modelUid: string,
  ) {
    if (event.pointerType === "mouse" && event.button !== 0) {
      return;
    }
    if (!selectedProvider || selectedProvider.models.length <= 1) {
      return;
    }

    pointerDragCleanupRef.current?.();

    const providerId = selectedProvider.id;
    const pointerId = event.pointerId;
    const startY = event.clientY;
    const initialOrder = [...selectedProvider.models];
    const prevBodyCursor = document.body.style.cursor;
    const prevBodyUserSelect = document.body.style.userSelect;
    let active = false;
    let moved = false;

    const cleanup = () => {
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", onPointerUp);
      window.removeEventListener("pointercancel", onPointerCancel);
      window.removeEventListener("blur", onWindowBlur);
      window.removeEventListener("keydown", onKeyDown, true);
      if (active) {
        document.body.style.cursor = prevBodyCursor;
        document.body.style.userSelect = prevBodyUserSelect;
        setDraggedModelUid(null);
      }
      pointerDragCleanupRef.current = null;
    };

    const onPointerMove = (moveEvent: PointerEvent) => {
      if (moveEvent.pointerId !== pointerId) return;
      if (!active) {
        if (Math.abs(moveEvent.clientY - startY) < 4) {
          return;
        }
        active = true;
        setDraggedModelUid(modelUid);
        document.body.style.cursor = "grabbing";
        document.body.style.userSelect = "none";
        window.getSelection()?.removeAllRanges();
      }

      moveEvent.preventDefault();
      const currentProvider = providersRef.current.find((p) => p.id === providerId);
      if (!currentProvider) return;
      const currentIndex = currentProvider.models.findIndex(
        (m) => m._uid === modelUid,
      );
      if (currentIndex === -1) return;

      let targetIndex = currentIndex;
      for (let i = currentIndex + 1; i < currentProvider.models.length; i += 1) {
        const rowEl = modelRowRefs.current.get(currentProvider.models[i]._uid);
        if (!rowEl) continue;
        const rect = rowEl.getBoundingClientRect();
        if (moveEvent.clientY > rect.top + rect.height / 2) {
          targetIndex = i;
        }
      }
      if (targetIndex === currentIndex) {
        for (let i = currentIndex - 1; i >= 0; i -= 1) {
          const rowEl = modelRowRefs.current.get(currentProvider.models[i]._uid);
          if (!rowEl) continue;
          const rect = rowEl.getBoundingClientRect();
          if (moveEvent.clientY < rect.top + rect.height / 2) {
            targetIndex = i;
          }
        }
      }

      if (targetIndex !== currentIndex) {
        moved = true;
        const reordered = reorderModels(
          currentProvider.models,
          currentIndex,
          targetIndex,
        ) as UiModelEntry[];
        updateProvider(providerId, (p) => ({
          ...p,
          models: reordered,
        }));
      }
    };

    const finishDrag = (cancelled: boolean) => {
      cleanup();
      if (!moved) return;
      if (cancelled) {
        updateProvider(providerId, (p) => ({
          ...p,
          models: initialOrder,
        }));
        return;
      }
      const currentProvider = providersRef.current.find((p) => p.id === providerId);
      const orderChanged =
        !!currentProvider &&
        (currentProvider.models.length !== initialOrder.length ||
          currentProvider.models.some((m, idx) => m._uid !== initialOrder[idx]?._uid));
      if (!orderChanged) return;
      const finalIndex =
        currentProvider.models.findIndex((m) => m._uid === modelUid);
      const movedModel =
        finalIndex >= 0 ? currentProvider.models[finalIndex] : undefined;
      if (movedModel) {
        setReorderAnnouncement(
          `${movedModel.displayName || movedModel.id || t("aiSettings.catalogTitle")} -> ${finalIndex + 1} / ${currentProvider.models.length}`,
        );
      }
      markDirty();
    };

    const onPointerUp = (upEvent: PointerEvent) => {
      if (upEvent.pointerId !== pointerId) return;
      finishDrag(false);
    };

    const onPointerCancel = (cancelEvent: PointerEvent) => {
      if (cancelEvent.pointerId !== pointerId) return;
      finishDrag(true);
    };

    const onWindowBlur = () => {
      finishDrag(false);
    };

    const onKeyDown = (keyEvent: KeyboardEvent) => {
      if (keyEvent.key === "Escape") {
        keyEvent.preventDefault();
        keyEvent.stopPropagation();
        finishDrag(true);
      }
    };

    pointerDragCleanupRef.current = cleanup;
    window.addEventListener("pointermove", onPointerMove, { passive: false });
    window.addEventListener("pointerup", onPointerUp);
    window.addEventListener("pointercancel", onPointerCancel);
    window.addEventListener("blur", onWindowBlur);
    window.addEventListener("keydown", onKeyDown, true);
  }

  function handleSetActiveModel(provider: UiProviderProfile, model: UiModelEntry) {
    setActiveProviderId(provider.id);
    setActiveModelId(model.id.trim());
    setActiveModelUid(model._uid);
    setActiveReasoningLevel((prev) => {
      if (!model.reasoningEnabled || model.reasoningLevels.length === 0) {
        return null;
      }
      if (
        prev &&
        model.reasoningLevels.some(
          (opt) => opt.level.trim().toLowerCase() === prev.toLowerCase(),
        )
      ) {
        return prev;
      }
      return model.reasoningLevels[0]?.level.trim() || null;
    });
    markDirty();
  }

  function handleToggleReasoning(providerId: string, model: UiModelEntry, checked: boolean) {
    updateModel(providerId, model._uid, (m) => ({
      ...m,
      reasoningEnabled: checked,
      reasoningLevels:
        checked && m.reasoningLevels.length === 0
          ? DEFAULT_REASONING_LEVELS.map((opt) => ({ ...opt }))
          : m.reasoningLevels,
    }));
    markDirty();
  }

  function handleUpdateReasoningRow(
    providerId: string,
    modelUid: string,
    rowIndex: number,
    patch: Partial<AiReasoningLevelOption>,
  ) {
    updateModel(providerId, modelUid, (m) => ({
      ...m,
      reasoningLevels: m.reasoningLevels.map((opt, idx) =>
        idx === rowIndex ? { ...opt, ...patch } : opt,
      ),
    }));
    markDirty();
  }

  function handleAddReasoningRow(providerId: string, modelUid: string) {
    updateModel(providerId, modelUid, (m) => ({
      ...m,
      reasoningLevels: [...m.reasoningLevels, { level: "", apiValue: "" }],
    }));
    markDirty();
  }

  function handleDeleteReasoningRow(providerId: string, modelUid: string, rowIndex: number) {
    updateModel(providerId, modelUid, (m) => ({
      ...m,
      reasoningLevels: m.reasoningLevels.filter((_, idx) => idx !== rowIndex),
    }));
    markDirty();
  }

  function validateAllProviders(): string | null {
    const invalidTokenMsg = t("aiSettings.validationInvalidToken");
    const outputExceedsMsg = t("aiSettings.validationOutputExceedsContext");

    for (const provider of providers) {
      const rawBaseUrl = provider.baseUrl?.trim() ?? "";
      if (
        !isLocalCliProtocol(provider.protocol) &&
        rawBaseUrl.length > 0 &&
        !isValidProviderBaseUrl(rawBaseUrl)
      ) {
        setSelectedProviderId(provider.id);
        setCustomSettingsOpen((prev) => ({ ...prev, [provider.id]: true }));
        return `${provider.displayName || provider.id}: ${t("aiSettings.validationInvalidBaseUrl")}`;
      }
      const seenModelIds = new Set<string>();
      for (const model of provider.models) {
        const modelId = model.id.trim();
        if (!modelId || modelId.length > 160 || hasControlChar(modelId)) {
          setSelectedProviderId(provider.id);
          return `${provider.displayName || provider.id}: ${t("aiSettings.modelIdPlaceholder")}`;
        }
        if (seenModelIds.has(modelId)) {
          setSelectedProviderId(provider.id);
          return `${provider.displayName || provider.id} (${modelId}): ${t("aiSettings.validationDuplicateModel")}`;
        }
        seenModelIds.add(modelId);

        const tokenCheck = validateModelTokens(model, invalidTokenMsg, outputExceedsMsg);
        if (tokenCheck.contextError) {
          setSelectedProviderId(provider.id);
          setExpandedModelUids((prev) => ({ ...prev, [model._uid]: true }));
          return `${provider.displayName || provider.id} / ${modelId}: ${tokenCheck.contextError}`;
        }
        if (tokenCheck.maxOutputError) {
          setSelectedProviderId(provider.id);
          setExpandedModelUids((prev) => ({ ...prev, [model._uid]: true }));
          return `${provider.displayName || provider.id} / ${modelId}: ${tokenCheck.maxOutputError}`;
        }
      }
    }
    return null;
  }

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
    if (savingRef.current) return;

    const validationError = validateAllProviders();
    if (validationError) {
      setSavedMsg(null);
      setError(validationError);
      return;
    }

    savingRef.current = true;
    clearAutoFetchTimer();
    userEditedFetchInputRef.current = null;
    if (inFlightFetchSigRef.current) {
      fetchSeqRef.current += 1;
      inFlightFetchSigRef.current = "";
      setFetchingModels(false);
      if (fetchedModels.length === 0 && !fetchError) {
        setFetchPanelProviderId(null);
      }
    }
    setError(null);
    setSavedMsg(null);
    setSaving(true);
    onSavingChangeRef.current?.(true);

    const savedDraftKeys: string[] = [];
    try {
      const plainProviders = toPlainProviders(providers);
      let aiPayload;

      if (plainProviders.length === 0) {
        aiPayload = buildAiConfigUpdate([], "", "", null);
      } else {
        const remainingSecretKeys = new Set(
          plainProviders.map((p) => p.secretKeyName),
        );

        // 1. Save non-empty draft API keys ONLY for remaining providers.
        for (const secretKeyName of remainingSecretKeys) {
          const draftVal = (keyDrafts[secretKeyName] ?? "").trim();
          if (draftVal.length > 0) {
            await saveByokSecret(secretKeyName, draftVal);
            savedDraftKeys.push(secretKeyName);
            if (mountedRef.current) {
              setKeyDrafts((prev) => {
                if (!(secretKeyName in prev)) return prev;
                const next = { ...prev };
                delete next[secretKeyName];
                return next;
              });
            }
          }
        }

        // 2. Persist full normalized multi-provider catalog.
        const effectiveProvider =
          plainProviders.find((p) => p.id === activeProviderId) ?? plainProviders[0];
        const effectiveModelId = effectiveProvider.models.some(
          (m) => m.id === activeModelId,
        )
          ? activeModelId
          : (effectiveProvider.models[0]?.id ?? "");

        aiPayload = buildAiConfigUpdate(
          plainProviders,
          effectiveProvider.id,
          effectiveModelId,
          effectiveModelId ? activeReasoningLevel : null,
        );
      }
      const nextSettings = await saveSettings({ ai: aiPayload });

      // 3. ONLY AFTER saveSettings succeeds: best-effort cleanup of unreferenced deletable orphan keys.
      const persistedSecretKeys = new Set(
        (nextSettings.ai?.providers ?? plainProviders).map(
          (p) => p.secretKeyName,
        ),
      );
      const keysToDelete = [...pendingDeletedSecretKeysRef.current].filter(
        (key) =>
          !persistedSecretKeys.has(key) && isDeletableProviderSecretKey(key),
      );
      pendingDeletedSecretKeysRef.current.clear();
      if (keysToDelete.length > 0) {
        await Promise.all(
          keysToDelete.map((key) => deleteSecret(key).catch(() => {})),
        );
      }

      // 4. Refresh secret key list and masked hints from DPAPI store.
      const refreshedKeys = await listSecretKeys().catch(() => [
        ...new Set([
          ...configuredKeys.filter((k) => !keysToDelete.includes(k)),
          ...savedDraftKeys,
        ]),
      ]);
      onConfiguredKeysChange(refreshedKeys);
      loadSecretHints();

      isDirtyRef.current = false;
      lastSyncedAiSnapshotRef.current = serializeAiConfigSnapshot(
        nextSettings.ai,
      );
      userEditedFetchInputRef.current = null;
      const savedNormalized = normalizeAiConfigForUi(nextSettings.ai);
      lastAutoFetchSigRef.current = "";

      if (mountedRef.current) {
        setHasUnsavedChanges(false);
        setKeyDrafts({});
        setShowKey(false);
        setSelectedProviderId(null);
        setConfirmDeleteProviderId(null);
        setAddMenuOpen(false);
        const mergedProviders = mergeSyncedUiProviders(
          providersRef.current,
          savedNormalized.providers,
          nextUid,
        );
        setActiveProviderId(savedNormalized.activeProviderId);
        setActiveModelId(savedNormalized.activeModelId);
        setActiveModelUid(
          findActiveModelUid(
            mergedProviders,
            savedNormalized.activeProviderId,
            savedNormalized.activeModelId,
          ),
        );
        setActiveReasoningLevel(savedNormalized.activeReasoningLevel);
        setProviders(mergedProviders);
        setSavedMsg(t("aiSettings.savedToast"));
      }

      onSettingsChange(nextSettings);
    } catch (err) {
      if (savedDraftKeys.length > 0) {
        if (mountedRef.current) {
          setKeyDrafts((prev) => {
            let changed = false;
            const next = { ...prev };
            for (const key of savedDraftKeys) {
              if (key in next) {
                delete next[key];
                changed = true;
              }
            }
            return changed ? next : prev;
          });
        }
        const refreshedKeys = await listSecretKeys().catch(() => [
          ...new Set([...configuredKeys, ...savedDraftKeys]),
        ]);
        onConfiguredKeysChange(refreshedKeys);
        loadSecretHints();
      }
      if (mountedRef.current) {
        setError(extractErrorMessage(err));
      }
    } finally {
      savingRef.current = false;
      if (mountedRef.current) {
        setSaving(false);
      }
      onSavingChangeRef.current?.(false);
    }
  }

  const invalidTokenMsg = t("aiSettings.validationInvalidToken");
  const outputExceedsMsg = t("aiSettings.validationOutputExceedsContext");

  const expandedEditorPanel = selectedProvider ? (
    <div
      id={`${formId}-panel-${selectedProvider.id}`}
      className="mt-3.5 space-y-4 border-t pt-4"
      style={{ borderColor: "var(--fictil-border)" }}
    >
      {/* Selected Provider Meta */}
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <span
          className="font-mono-tech rounded-md px-2 py-0.5 text-[11px]"
          style={{
            backgroundColor: "var(--fictil-surface-muted)",
            color: "var(--fictil-ink-muted)",
          }}
        >
          {selectedProvider.id}
        </span>
        <span
          className="font-mono-tech rounded-md px-2 py-0.5 text-[11px]"
          style={{
            backgroundColor: "var(--fictil-surface-muted)",
            color: "var(--fictil-ink-muted)",
          }}
        >
          {protocolShortBadge(selectedProvider.protocol)}
        </span>
      </div>

      {/* Local CLI Subscription Status Panel OR API Key Input Block */}
          {selectedIsLocalCli ? (
            <div
              className="space-y-3 rounded-xl border p-3.5"
              style={{
                borderColor: "var(--fictil-border-strong)",
                backgroundColor: "var(--fictil-surface)",
              }}
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-xs font-semibold">
                    {t("aiSettings.localCli.title")}
                  </span>
                  <span
                    role="status"
                    className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10px] font-semibold"
                    style={
                      selectedCliStatus?.installed &&
                      selectedCliStatus.authStatus === "authenticated"
                        ? {
                            backgroundColor: "var(--fictil-sage-soft)",
                            color: "var(--fictil-sage)",
                          }
                        : selectedCliStatus?.installed &&
                            selectedCliStatus.authStatus === "unknown"
                          ? {
                              backgroundColor: "var(--fictil-surface-muted)",
                              color: "var(--fictil-ink)",
                            }
                          : {
                              backgroundColor: "var(--fictil-amber-soft)",
                              color: "var(--fictil-amber)",
                            }
                    }
                  >
                    {selectedCliStatus?.installed &&
                    selectedCliStatus.authStatus !== "unauthenticated" ? (
                      <CheckIcon className="h-3 w-3 shrink-0" />
                    ) : (
                      <AlertIcon className="h-3 w-3 shrink-0" />
                    )}
                    <span>
                      {detectingClis && !selectedCliStatus
                        ? t("aiSettings.localCli.checking")
                        : !selectedCliStatus || !selectedCliStatus.installed
                          ? t("aiSettings.localCli.statusMissing")
                          : selectedCliStatus.authStatus === "authenticated"
                            ? t("aiSettings.localCli.statusReady")
                            : selectedCliStatus.authStatus === "unauthenticated"
                              ? t("aiSettings.localCli.statusInstalledUnauth")
                              : t("aiSettings.localCli.statusInstalledUnknown")}
                    </span>
                  </span>
                </div>

                <button
                  type="button"
                  disabled={detectingClis}
                  onClick={() => {
                    const customPath = selectedProvider.cliPath?.trim();
                    loadLocalClis(
                      customPath
                        ? { [selectedProvider.protocol]: customPath }
                        : undefined,
                    );
                  }}
                  className="inline-flex min-h-7 items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-medium transition hover:bg-[var(--fictil-surface-muted)] disabled:opacity-60"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-bg)",
                    color: "var(--fictil-ink)",
                  }}
                >
                  <RefreshIcon
                    className={`h-3 w-3 ${detectingClis ? "motion-safe:animate-spin" : ""}`}
                  />
                  <span>{t("aiSettings.localCli.refresh")}</span>
                </button>
              </div>

              {selectedCliStatus?.installed && (
                <div
                  className="space-y-1 text-[11px]"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {selectedCliStatus.version && (
                    <p>
                      <span className="font-semibold">
                        {t("aiSettings.localCli.versionLabel")}:{" "}
                      </span>
                      <span className="font-mono-tech">
                        {selectedCliStatus.version}
                        {selectedCliStatus.authDetail
                          ? ` · ${selectedCliStatus.authDetail}`
                          : ""}
                      </span>
                    </p>
                  )}
                  {selectedCliStatus.executablePath && (
                    <p className="break-all">
                      <span className="font-semibold">
                        {t("aiSettings.localCli.pathLabel")}:{" "}
                      </span>
                      <span className="font-mono-tech">
                        {selectedCliStatus.executablePath}
                      </span>
                    </p>
                  )}
                </div>
              )}

              {(!selectedCliStatus?.installed ||
                selectedCliStatus.authStatus === "unauthenticated") && (
                <p
                  className="rounded-lg px-2.5 py-1.5 font-mono-tech text-[11px]"
                  style={{
                    backgroundColor: "var(--fictil-amber-soft)",
                    color: "var(--fictil-amber)",
                  }}
                >
                  {t("aiSettings.localCli.loginHint", {
                    command:
                      selectedCliStatus?.loginCommand ||
                      (selectedProvider.protocol === "claude_cli"
                        ? "claude auth login"
                        : selectedProvider.protocol === "codex_cli"
                          ? "codex login"
                          : "gemini"),
                  })}
                </p>
              )}

              {selectedProvider.protocol === "gemini_cli" && (
                <p
                  className="text-[11px] leading-relaxed"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("aiSettings.localCli.geminiAuthNote")}
                </p>
              )}

              <div className="space-y-1">
                <label htmlFor={cliPathId} className="block text-xs font-semibold">
                  {t("aiSettings.localCli.customPathLabel")}
                </label>
                <input
                  id={cliPathId}
                  type="text"
                  value={selectedProvider.cliPath ?? ""}
                  spellCheck={false}
                  autoCorrect="off"
                  autoCapitalize="none"
                  autoComplete="off"
                  aria-describedby={cliPathHelpId}
                  placeholder={t("aiSettings.localCli.customPathPlaceholder")}
                  onChange={(e) => {
                    const val = e.target.value;
                    userEditedFetchInputRef.current = selectedProvider.id;
                    updateProvider(selectedProvider.id, (p) => ({
                      ...p,
                      cliPath: val || null,
                    }));
                    markDirty();
                  }}
                  className="fictil-input font-mono-tech w-full rounded-xl px-3 py-2 text-xs"
                />
                <p
                  id={cliPathHelpId}
                  className="text-[11px]"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("aiSettings.localCli.customPathHelp")}
                </p>
              </div>

              <p
                className="flex items-start gap-1.5 text-[11px] leading-relaxed"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                <ShieldKeyIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                <span>{t("aiSettings.localCli.securityNote")}</span>
              </p>
            </div>
          ) : (
            <div className="space-y-1.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <label htmlFor={apiKeyId} className="text-xs font-semibold">
                  {t("aiSettings.apiKeyLabel")}
                </label>
                <span
                  className="font-mono-tech inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[10px] font-semibold"
                  style={
                    selectedKeyConfigured
                      ? {
                          backgroundColor: "var(--fictil-sage-soft)",
                          color: "var(--fictil-sage)",
                        }
                      : selectedIsLoopback
                        ? {
                            backgroundColor: "var(--fictil-surface-muted)",
                            color: "var(--fictil-ink-muted)",
                          }
                        : {
                            backgroundColor: "var(--fictil-amber-soft)",
                            color: "var(--fictil-amber)",
                          }
                  }
                >
                  {selectedKeyConfigured && <CheckIcon className="h-3 w-3" />}
                  <span>
                    {selectedKeyConfigured
                      ? t("aiSettings.configuredBadge", { key: selectedSecretKey })
                      : t("aiSettings.notConfiguredBadge", { key: selectedSecretKey })}
                  </span>
                </span>
              </div>

              <div className="flex items-stretch gap-2">
                <input
                  id={apiKeyId}
                  type={showKey ? "text" : "password"}
                  value={selectedDraftKey}
                  autoComplete="new-password"
                  spellCheck={false}
                  autoCorrect="off"
                  autoCapitalize="none"
                  placeholder={selectedKeyHint || t("aiSettings.keyPlaceholderEmpty")}
                  onChange={(e) => {
                    const val = e.target.value;
                    userEditedFetchInputRef.current = selectedProvider.id;
                    setKeyDrafts((prev) => ({
                      ...prev,
                      [selectedSecretKey]: val,
                    }));
                    markDirty();
                  }}
                  className="fictil-input font-mono-tech min-w-0 flex-1 rounded-xl px-3.5 py-2 text-xs sm:text-sm"
                />
                <button
                  type="button"
                  aria-pressed={showKey}
                  aria-label={
                    showKey
                      ? t("aiSettings.hideDraftKey")
                      : t("aiSettings.showDraftKey")
                  }
                  onClick={() => setShowKey((prev) => !prev)}
                  className="inline-flex min-w-10 items-center justify-center rounded-xl border px-2.5 transition hover:bg-[var(--fictil-surface)]"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface-muted)",
                  }}
                >
                  <EyeIcon off={showKey} className="h-4 w-4" />
                </button>
              </div>

              {selectedKeyConfigured ? (
                <p
                  className="flex items-center gap-1.5 text-xs font-medium"
                  style={{ color: "var(--fictil-sage)" }}
                >
                  <CheckIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>
                    {t("aiSettings.savedKeyHint", {
                      hint: selectedKeyHint || selectedSecretKey,
                    })}
                  </span>
                </p>
              ) : selectedIsLoopback ? (
                <p
                  className="flex items-center gap-1.5 text-xs"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  <ShieldKeyIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>{t("aiSettings.loopbackNoKeyHint")}</span>
                </p>
              ) : (
                <p
                  className="flex items-center gap-1.5 text-xs"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  <ShieldKeyIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>
                    {t("aiSettings.securityNote")}{" "}
                    <span className="font-mono-tech font-medium">{selectedSecretKey}</span>
                  </span>
                </p>
              )}
            </div>
          )}

          {/* 3. Collapsible Custom & Protocol Settings */}
          <div
            className="border-t pt-3"
            style={{ borderColor: "var(--fictil-border)" }}
          >
            <button
              type="button"
              aria-expanded={isCustomOpen}
              aria-controls={customPanelId}
              onClick={() =>
                setCustomSettingsOpen((prev) => ({
                  ...prev,
                  [selectedProvider.id]: !isCustomOpen,
                }))
              }
              className="inline-flex min-h-8 items-center gap-1.5 rounded-lg px-1.5 py-1 text-xs font-semibold transition hover:bg-[var(--fictil-surface-muted)]"
              style={{ color: "var(--fictil-ink)" }}
            >
              {isCustomOpen ? (
                <ChevronDownIcon className="h-4 w-4 shrink-0" />
              ) : (
                <ChevronRightIcon className="h-4 w-4 shrink-0" />
              )}
              <span>{t("aiSettings.customSettingsToggle")}</span>
            </button>

            {isCustomOpen && (
              <div
                id={customPanelId}
                className="mt-3 grid gap-3.5 sm:grid-cols-2"
              >
                <div>
                  <label
                    htmlFor={displayNameId}
                    className="mb-1 block text-xs font-semibold"
                  >
                    {t("aiSettings.displayNameLabel")}
                  </label>
                  <input
                    id={displayNameId}
                    type="text"
                    value={selectedProvider.displayName}
                    placeholder={t("aiSettings.displayNamePlaceholder")}
                    onChange={(e) => {
                      const val = e.target.value;
                      updateProvider(selectedProvider.id, (p) => ({
                        ...p,
                        displayName: val,
                      }));
                      markDirty();
                    }}
                    className="fictil-input w-full rounded-xl px-3 py-2 text-xs"
                  />
                </div>

                <div>
                  <label
                    htmlFor={protocolId}
                    className="mb-1 block text-xs font-semibold"
                  >
                    {t("aiSettings.protocolLabel")}
                  </label>
                  <select
                    id={protocolId}
                    value={selectedProvider.protocol}
                    onChange={(e) => {
                      const val = e.target.value as AiProviderKind;
                      userEditedFetchInputRef.current = selectedProvider.id;
                      updateProvider(selectedProvider.id, (p) => ({
                        ...p,
                        protocol: val,
                      }));
                      markDirty();
                    }}
                    className="fictil-input w-full rounded-xl px-3 py-2 text-xs"
                  >
                    {PROTOCOLS.map((proto) => (
                      <option key={proto} value={proto}>
                        {t(`aiSettings.protocols.${proto}`)}
                      </option>
                    ))}
                  </select>
                </div>

                {!selectedIsLocalCli && (
                  <div>
                    <label
                      htmlFor={baseUrlId}
                      className="mb-1 block text-xs font-semibold"
                    >
                      {t("aiSettings.baseUrlLabel")}
                    </label>
                    <input
                      id={baseUrlId}
                      type="url"
                      value={selectedProvider.baseUrl ?? ""}
                      spellCheck={false}
                      autoComplete="off"
                      aria-invalid={selectedBaseUrlInvalid || undefined}
                      placeholder={AI_PROVIDER_DEFAULT_BASE_URLS[selectedProvider.protocol]}
                      onChange={(e) => {
                        const val = e.target.value;
                        userEditedFetchInputRef.current = selectedProvider.id;
                        updateProvider(selectedProvider.id, (p) => ({
                          ...p,
                          baseUrl: val || null,
                        }));
                        markDirty();
                      }}
                      className="fictil-input font-mono-tech w-full rounded-xl px-3 py-2 text-xs"
                    />
                    {selectedBaseUrlInvalid && (
                      <p
                        role="alert"
                        className="mt-1 text-[11px]"
                        style={{ color: "var(--fictil-danger)" }}
                      >
                        {t("aiSettings.validationInvalidBaseUrl")}
                      </p>
                    )}
                  </div>
                )}

                <div>
                  <label
                    htmlFor={retryPolicyId}
                    className="mb-1 block text-xs font-semibold"
                  >
                    {t("aiSettings.retryPolicyLabel")}
                  </label>
                  <select
                    id={retryPolicyId}
                    value={selectedProvider.retryPolicy}
                    onChange={(e) => {
                      const val = e.target.value as AiRetryPolicy;
                      updateProvider(selectedProvider.id, (p) => ({
                        ...p,
                        retryPolicy: val,
                      }));
                      markDirty();
                    }}
                    className="fictil-input w-full rounded-xl px-3 py-2 text-xs"
                  >
                    {AI_RETRY_POLICIES.map((policy) => (
                      <option key={policy} value={policy}>
                        {t(`aiSettings.retryPolicies.${policy}`)}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
            )}
          </div>

          {/* 4. Model Catalog Section */}
          <div
            className="space-y-3 border-t pt-4"
            style={{ borderColor: "var(--fictil-border)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="text-sm font-semibold">{t("aiSettings.catalogTitle")}</h3>
                <span
                  className="text-xs"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("aiSettings.catalogCount", {
                    count: selectedProvider.models.length,
                  })}
                </span>
              </div>

              <button
                type="button"
                disabled={fetchingModels}
                onClick={() => void handleFetchModels()}
                className="inline-flex min-h-8 items-center gap-1.5 rounded-lg border px-2.5 py-1 text-xs font-medium transition hover:bg-[var(--fictil-surface-muted)] disabled:opacity-60"
                style={{
                  borderColor: "var(--fictil-border-strong)",
                  backgroundColor: "var(--fictil-surface)",
                  color: "var(--fictil-ink)",
                }}
              >
                <RefreshIcon
                  className={`h-3.5 w-3.5 ${fetchingModels ? "motion-safe:animate-spin" : ""}`}
                />
                <span>
                  {fetchingModels
                    ? t("aiSettings.fetchingModels")
                    : t("aiSettings.fetchModels")}
                </span>
              </button>
            </div>

            {/* Inline Fetched Models Picker Panel (instant-toggle) */}
            {fetchPanelProviderId === selectedProvider.id && (
              <div
                className="space-y-2.5 rounded-xl border p-3"
                style={{
                  borderColor: "var(--fictil-border-strong)",
                  backgroundColor: "var(--fictil-surface)",
                }}
              >
                <div className="flex items-center gap-2">
                  <input
                    id={fetchSearchId}
                    type="search"
                    value={fetchSearch}
                    aria-label={t("aiSettings.fetchModelsSearchPlaceholder")}
                    placeholder={t("aiSettings.fetchModelsSearchPlaceholder")}
                    onChange={(e) => setFetchSearch(e.target.value)}
                    className="fictil-input min-w-0 flex-1 rounded-lg px-2.5 py-1.5 text-xs"
                  />
                  <button
                    type="button"
                    onClick={() => {
                      clearAutoFetchTimer();
                      fetchSeqRef.current += 1;
                      inFlightFetchSigRef.current = "";
                      setFetchingModels(false);
                      setFetchPanelProviderId(null);
                      setFetchError(null);
                    }}
                    className="inline-flex min-h-8 shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1 text-xs font-medium transition hover:bg-[var(--fictil-surface-muted)]"
                    style={{
                      borderColor: "var(--fictil-border)",
                      color: "var(--fictil-ink)",
                    }}
                  >
                    <CloseIcon className="h-3.5 w-3.5" />
                    <span>{t("aiSettings.fetchModelsCollapse")}</span>
                  </button>
                </div>

                {fetchingModels ? (
                  <p
                    role="status"
                    className="flex items-center justify-center gap-2 py-3 text-xs"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
                    <span>{t("aiSettings.autoFetchingModels")}</span>
                  </p>
                ) : fetchError ? (
                  <div className="flex flex-wrap items-start justify-between gap-2.5">
                    <p
                      role="alert"
                      className="flex min-w-0 flex-1 items-start gap-1.5 text-xs"
                      style={{ color: "var(--fictil-danger)" }}
                    >
                      <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                      <span className="break-words">{fetchError}</span>
                    </p>
                    <button
                      type="button"
                      onClick={() => void handleFetchModels()}
                      className="inline-flex min-h-7 shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1 text-xs font-semibold transition hover:bg-[var(--fictil-surface-muted)]"
                      style={{
                        borderColor: "var(--fictil-border-strong)",
                        backgroundColor: "var(--fictil-bg)",
                        color: "var(--fictil-ink)",
                      }}
                    >
                      <RefreshIcon className="h-3 w-3" />
                      <span>{t("aiSettings.fetchModelsRetry")}</span>
                    </button>
                  </div>
                ) : filteredFetchedModels.length === 0 ? (
                  <p className="py-2 text-center text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("aiSettings.fetchModelsEmpty")}
                  </p>
                ) : (
                  <>
                    <p
                      className="text-[11px] font-medium"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("aiSettings.fetchModelsCount", {
                        count: filteredFetchedModels.length,
                      })}
                    </p>
                    <div className="fictil-scroll max-h-48 space-y-1 overflow-y-auto pr-1">
                      {filteredFetchedModels.map((item) => {
                        const checked = existingModelIdSet.has(item.id.trim());
                        return (
                          <label
                            key={item.id}
                            className="flex cursor-pointer items-center justify-between gap-2 rounded-lg px-2 py-1.5 text-xs transition hover:bg-[var(--fictil-surface-muted)]"
                          >
                            <span className="flex min-w-0 items-center gap-2">
                              <input
                                type="checkbox"
                                checked={checked}
                                onChange={() => handleToggleFetchedModel(item)}
                                className="fictil-accent-check h-3.5 w-3.5 shrink-0"
                              />
                              <span className="min-w-0">
                                <span className="block truncate font-medium">
                                  {item.displayName || item.id}
                                </span>
                                {item.displayName && item.displayName !== item.id && (
                                  <span
                                    className="font-mono-tech block truncate text-[10px]"
                                    style={{ color: "var(--fictil-ink-muted)" }}
                                  >
                                    {item.id}
                                  </span>
                                )}
                              </span>
                            </span>
                            {checked && (
                              <span
                                className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                                style={{
                                  backgroundColor: "var(--fictil-accent-soft)",
                                  color: "var(--fictil-accent)",
                                }}
                              >
                                {t("aiSettings.fetchModelsAlreadyAdded")}
                              </span>
                            )}
                          </label>
                        );
                      })}
                    </div>
                  </>
                )}
              </div>
            )}

            {/* Model Rows List or Dashed Empty Box */}
            {selectedProvider.models.length === 0 ? (
              <div
                className="rounded-xl border border-dashed px-4 py-5 text-center text-xs"
                style={{
                  borderColor: "var(--fictil-border-strong)",
                  color: "var(--fictil-ink-muted)",
                }}
              >
                <p>
                  {selectedIsLocalCli
                    ? t("aiSettings.emptyModelsCliHint")
                    : selectedIsLoopback
                      ? t("aiSettings.emptyModelsLoopbackHint")
                      : t("aiSettings.emptyModelsHint")}
                </p>
              </div>
            ) : (
              <div className="space-y-2">
              {selectedProvider.models.map((model, index) => {
                const isExpanded = Boolean(expandedModelUids[model._uid]);
                const trimmedId = model.id.trim();
                const isActiveModel =
                  selectedProvider.id === activeProviderId &&
                  model._uid === activeModelUid;
                const isDuplicate =
                  trimmedId.length > 0 && duplicateModelIdsForSelected.has(trimmedId);
                const tokenValidation = validateModelTokens(
                  model,
                  invalidTokenMsg,
                  outputExceedsMsg,
                );
                const isDragging = draggedModelUid === model._uid;

                return (
                  <div
                    key={model._uid}
                    ref={(el) => {
                      if (el) modelRowRefs.current.set(model._uid, el);
                      else modelRowRefs.current.delete(model._uid);
                    }}
                    className={`relative rounded-xl border transition ${
                      isDragging ? "z-10" : ""
                    }`}
                    style={{
                      borderColor:
                        isDragging || isActiveModel
                          ? "var(--fictil-accent)"
                          : "var(--fictil-border)",
                      backgroundColor: isDragging
                        ? "var(--fictil-accent-soft)"
                        : "var(--fictil-surface)",
                      boxShadow: isDragging
                        ? "0 8px 20px color-mix(in oklab, var(--fictil-ink) 14%, transparent)"
                        : undefined,
                    }}
                  >
                    {/* Collapsed / Header Row */}
                    <div className="flex items-center gap-1.5 p-2 sm:p-2.5">
                      {/* Active model radio/check button */}
                      <button
                        type="button"
                        aria-pressed={isActiveModel}
                        aria-label={t("aiSettings.setActiveModel")}
                        title={t("aiSettings.setActiveModel")}
                        onClick={() => handleSetActiveModel(selectedProvider, model)}
                        className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-full border transition hover:bg-[var(--fictil-accent-soft)]"
                        style={
                          isActiveModel
                            ? {
                                borderColor: "var(--fictil-accent)",
                                backgroundColor: "var(--fictil-accent)",
                                color: "var(--fictil-accent-ink)",
                              }
                            : {
                                borderColor: "var(--fictil-border-strong)",
                                backgroundColor: "var(--fictil-surface)",
                              }
                        }
                      >
                        {isActiveModel && <CheckIcon className="h-3.5 w-3.5" />}
                      </button>

                      {/* Drag & Keyboard Reorder Handle */}
                      <button
                        ref={(el) => {
                          if (el) dragHandleRefs.current.set(model._uid, el);
                          else dragHandleRefs.current.delete(model._uid);
                        }}
                        type="button"
                        draggable={false}
                        disabled={selectedProvider.models.length <= 1}
                        aria-label={t("aiSettings.dragToReorder")}
                        title={t("aiSettings.dragToReorder")}
                        onDragStart={(e) => e.preventDefault()}
                        onPointerDown={(e) => handleDragHandlePointerDown(e, model._uid)}
                        onKeyDown={(e) => {
                          if (e.key === "ArrowUp") {
                            e.preventDefault();
                            handleMoveModel(index, index - 1, true);
                          } else if (e.key === "ArrowDown") {
                            e.preventDefault();
                            handleMoveModel(index, index + 1, true);
                          }
                        }}
                        className="inline-flex h-7 w-6 shrink-0 cursor-grab items-center justify-center rounded-lg transition hover:bg-[var(--fictil-surface-muted)] active:cursor-grabbing disabled:cursor-not-allowed disabled:opacity-35"
                        style={{
                          color: isDragging
                            ? "var(--fictil-accent)"
                            : "var(--fictil-ink-muted)",
                          touchAction: "none",
                          userSelect: "none",
                          WebkitUserSelect: "none",
                        }}
                      >
                        <GripIcon className="h-3.5 w-3.5" />
                      </button>

                      {/* Model ID & Display Name Inputs */}
                      <div className="grid min-w-0 flex-1 grid-cols-1 gap-1.5 sm:grid-cols-2">
                        <input
                          type="text"
                          value={model.id}
                          spellCheck={false}
                          autoComplete="off"
                          aria-label={t("aiSettings.modelIdPlaceholder")}
                          aria-invalid={isDuplicate || undefined}
                          placeholder={t("aiSettings.modelIdPlaceholder")}
                          onChange={(e) => {
                            const val = e.target.value;
                            updateModel(selectedProvider.id, model._uid, (m) => ({
                              ...m,
                              id: val,
                            }));
                            if (
                              selectedProvider.id === activeProviderId &&
                              model._uid === activeModelUid
                            ) {
                              setActiveModelId(val.trim());
                            }
                            markDirty();
                          }}
                          className="fictil-input font-mono-tech min-w-0 w-full rounded-lg px-2.5 py-1.5 text-xs"
                        />
                        <input
                          type="text"
                          value={model.displayName}
                          aria-label={t("aiSettings.modelDisplayNamePlaceholder")}
                          placeholder={t("aiSettings.modelDisplayNamePlaceholder")}
                          onChange={(e) => {
                            const val = e.target.value;
                            updateModel(selectedProvider.id, model._uid, (m) => ({
                              ...m,
                              displayName: val,
                            }));
                            markDirty();
                          }}
                          className="fictil-input min-w-0 w-full rounded-lg px-2.5 py-1.5 text-xs"
                        />
                      </div>

                      {/* Expand & Delete controls */}
                      <div className="flex shrink-0 items-center gap-0.5">
                        <button
                          type="button"
                          aria-expanded={isExpanded}
                          aria-label={
                            isExpanded
                              ? t("aiSettings.collapseModelDetails")
                              : t("aiSettings.expandModelDetails")
                          }
                          title={
                            isExpanded
                              ? t("aiSettings.collapseModelDetails")
                              : t("aiSettings.expandModelDetails")
                          }
                          onClick={() =>
                            setExpandedModelUids((prev) => ({
                              ...prev,
                              [model._uid]: !isExpanded,
                            }))
                          }
                          className="inline-flex h-7 w-7 items-center justify-center rounded-lg transition hover:bg-[var(--fictil-surface-muted)]"
                          style={{ color: "var(--fictil-ink)" }}
                        >
                          {isExpanded ? (
                            <ChevronDownIcon className="h-4 w-4" />
                          ) : (
                            <ChevronRightIcon className="h-4 w-4" />
                          )}
                        </button>
                        <button
                          type="button"
                          aria-label={t("aiSettings.deleteModel")}
                          title={t("aiSettings.deleteModel")}
                          onClick={() => handleDeleteModel(model)}
                          className="inline-flex h-7 w-7 items-center justify-center rounded-lg transition hover:bg-[var(--fictil-danger-soft)]"
                          style={{ color: "var(--fictil-danger)" }}
                        >
                          <TrashIcon className="h-3.5 w-3.5" />
                        </button>
                      </div>
                    </div>

                    {isDuplicate && (
                      <p
                        role="alert"
                        className="px-3 pb-2 text-[11px]"
                        style={{ color: "var(--fictil-danger)" }}
                      >
                        {t("aiSettings.validationDuplicateModel")}
                      </p>
                    )}

                    {/* Expanded Model Details Panel */}
                    {isExpanded && (
                      <div
                        className="space-y-4 border-t px-3.5 py-3.5"
                        style={{
                          borderColor: "var(--fictil-border)",
                          backgroundColor: "var(--fictil-surface-muted)",
                        }}
                      >
                        {/* Context Window & Max Output Tokens */}
                        <div className="grid gap-3 sm:grid-cols-2">
                          <div className="space-y-1">
                            <label
                              htmlFor={`${formId}-ctx-${model._uid}`}
                              className="block text-xs font-semibold"
                            >
                              {t("aiSettings.contextWindowLabel")}
                            </label>
                            <input
                              id={`${formId}-ctx-${model._uid}`}
                              type="text"
                              value={model.contextDraft}
                              spellCheck={false}
                              aria-invalid={Boolean(tokenValidation.contextError) || undefined}
                              placeholder={t("aiSettings.contextWindowPlaceholder")}
                              onChange={(e) => {
                                const val = e.target.value;
                                updateModel(selectedProvider.id, model._uid, (m) => ({
                                  ...m,
                                  contextDraft: val,
                                  contextWindow: val.trim() ? parseTokenCount(val) : null,
                                }));
                                markDirty();
                              }}
                              className="fictil-input font-mono-tech w-full rounded-lg px-2.5 py-1.5 text-xs"
                            />
                            {tokenValidation.contextError && (
                              <p
                                role="alert"
                                className="text-[11px]"
                                style={{ color: "var(--fictil-danger)" }}
                              >
                                {tokenValidation.contextError}
                              </p>
                            )}
                          </div>

                          <div className="space-y-1">
                            <label
                              htmlFor={`${formId}-out-${model._uid}`}
                              className="block text-xs font-semibold"
                            >
                              {t("aiSettings.maxOutputTokensLabel")}
                            </label>
                            <input
                              id={`${formId}-out-${model._uid}`}
                              type="text"
                              value={model.maxOutputDraft}
                              spellCheck={false}
                              aria-invalid={Boolean(tokenValidation.maxOutputError) || undefined}
                              placeholder={t("aiSettings.maxOutputTokensPlaceholder")}
                              onChange={(e) => {
                                const val = e.target.value;
                                updateModel(selectedProvider.id, model._uid, (m) => ({
                                  ...m,
                                  maxOutputDraft: val,
                                  maxOutputTokens: val.trim() ? parseTokenCount(val) : null,
                                }));
                                markDirty();
                              }}
                              className="fictil-input font-mono-tech w-full rounded-lg px-2.5 py-1.5 text-xs"
                            />
                            {tokenValidation.maxOutputError && (
                              <p
                                role="alert"
                                className="text-[11px]"
                                style={{ color: "var(--fictil-danger)" }}
                              >
                                {tokenValidation.maxOutputError}
                              </p>
                            )}
                          </div>
                        </div>

                        {/* Supported Inputs */}
                        <div className="space-y-1.5">
                          <span className="block text-xs font-semibold">
                            {t("aiSettings.inputTypesLabel")}
                          </span>
                          <div className="flex flex-wrap items-center gap-4 text-xs">
                            <label className="flex cursor-pointer items-center gap-2 font-medium">
                              <input
                                type="checkbox"
                                checked={model.inputs.text}
                                onChange={(e) => {
                                  const checked = e.target.checked;
                                  updateModel(selectedProvider.id, model._uid, (m) => ({
                                    ...m,
                                    inputs: { ...m.inputs, text: checked },
                                  }));
                                  markDirty();
                                }}
                                className="fictil-accent-check h-4 w-4"
                              />
                              <span>{t("aiSettings.inputText")}</span>
                            </label>

                            <label className="flex cursor-pointer items-center gap-2 font-medium">
                              <input
                                type="checkbox"
                                checked={model.inputs.image}
                                onChange={(e) => {
                                  const checked = e.target.checked;
                                  updateModel(selectedProvider.id, model._uid, (m) => ({
                                    ...m,
                                    inputs: { ...m.inputs, image: checked },
                                  }));
                                  markDirty();
                                }}
                                className="fictil-accent-check h-4 w-4"
                              />
                              <span>{t("aiSettings.inputImage")}</span>
                            </label>
                          </div>
                        </div>

                        {/* Reasoning Tiers */}
                        <div
                          className="space-y-2.5 border-t pt-3"
                          style={{ borderColor: "var(--fictil-border)" }}
                        >
                          <div className="flex items-start justify-between gap-3">
                            <div className="min-w-0">
                              <span className="block text-xs font-semibold">
                                {t("aiSettings.reasoningLabel")}
                              </span>
                              <p
                                className="mt-0.5 text-[11px]"
                                style={{ color: "var(--fictil-ink-muted)" }}
                              >
                                {t("aiSettings.reasoningHint")}
                              </p>
                            </div>
                            <input
                              type="checkbox"
                              aria-label={t("aiSettings.reasoningLabel")}
                              checked={model.reasoningEnabled}
                              onChange={(e) =>
                                handleToggleReasoning(
                                  selectedProvider.id,
                                  model,
                                  e.target.checked,
                                )
                              }
                              className="fictil-switch mt-0.5"
                              {...SWITCH_ATTRS}
                            />
                          </div>

                          {model.reasoningEnabled && (
                            <div className="space-y-2">
                              <div
                                className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_2rem] gap-2 px-0.5 text-[11px] font-semibold"
                                style={{ color: "var(--fictil-ink-muted)" }}
                              >
                                <span>{t("aiSettings.reasoningTierCol")}</span>
                                <span>{t("aiSettings.reasoningApiValueCol")}</span>
                                <span />
                              </div>

                              {model.reasoningLevels.map((opt, rowIdx) => {
                                const isOffTier =
                                  opt.level.trim().toLowerCase() === "off";
                                return (
                                  <div
                                    key={`${model._uid}-r-${rowIdx}`}
                                    className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_2rem] items-center gap-2"
                                  >
                                    <input
                                      type="text"
                                      list={reasoningDatalistId}
                                      value={opt.level}
                                      spellCheck={false}
                                      aria-label={t("aiSettings.reasoningTierCol")}
                                      placeholder="low"
                                      onChange={(e) =>
                                        handleUpdateReasoningRow(
                                          selectedProvider.id,
                                          model._uid,
                                          rowIdx,
                                          { level: e.target.value },
                                        )
                                      }
                                      className="fictil-input font-mono-tech min-w-0 w-full rounded-lg px-2.5 py-1.5 text-xs"
                                    />
                                    <input
                                      type="text"
                                      value={opt.apiValue}
                                      spellCheck={false}
                                      aria-label={t("aiSettings.reasoningApiValueCol")}
                                      placeholder={
                                        isOffTier
                                          ? t("aiSettings.reasoningOffPlaceholder")
                                          : opt.level || ""
                                      }
                                      onChange={(e) =>
                                        handleUpdateReasoningRow(
                                          selectedProvider.id,
                                          model._uid,
                                          rowIdx,
                                          { apiValue: e.target.value },
                                        )
                                      }
                                      className="fictil-input font-mono-tech min-w-0 w-full rounded-lg px-2.5 py-1.5 text-xs"
                                    />
                                    <button
                                      type="button"
                                      aria-label={t("aiSettings.removeReasoningTier")}
                                      title={t("aiSettings.removeReasoningTier")}
                                      onClick={() =>
                                        handleDeleteReasoningRow(
                                          selectedProvider.id,
                                          model._uid,
                                          rowIdx,
                                        )
                                      }
                                      className="inline-flex h-8 w-8 items-center justify-center rounded-lg transition hover:bg-[var(--fictil-danger-soft)]"
                                      style={{ color: "var(--fictil-danger)" }}
                                    >
                                      <TrashIcon className="h-3.5 w-3.5" />
                                    </button>
                                  </div>
                                );
                              })}

                              <button
                                type="button"
                                onClick={() =>
                                  handleAddReasoningRow(selectedProvider.id, model._uid)
                                }
                                className="inline-flex min-h-8 items-center gap-1 rounded-lg border border-dashed px-2.5 py-1 text-xs font-medium transition hover:bg-[var(--fictil-surface)]"
                                style={{
                                  borderColor: "var(--fictil-border-strong)",
                                  color: "var(--fictil-ink)",
                                }}
                              >
                                <PlusIcon className="h-3.5 w-3.5" />
                                <span>{t("aiSettings.addReasoningTier")}</span>
                              </button>
                            </div>
                          )}
                        </div>
                      </div>
                    )}
                  </div>
                );
              })}
              </div>
            )}

            <button
              type="button"
              onClick={handleAddModel}
              className="inline-flex min-h-8 items-center gap-1 rounded-lg border px-2.5 py-1 text-xs font-semibold transition hover:bg-[var(--fictil-accent-soft)]"
              style={{
                borderColor: "var(--fictil-accent)",
                backgroundColor: "var(--fictil-surface)",
                color: "var(--fictil-accent)",
              }}
            >
              <PlusIcon className="h-3.5 w-3.5" />
              <span>{t("aiSettings.addModel")}</span>
            </button>
          </div>
    </div>
  ) : null;

  const fields = (
    <>
      <datalist id={reasoningDatalistId}>
        <option value="off" />
        <option value="low" />
        <option value="medium" />
        <option value="high" />
        <option value="xhigh" />
      </datalist>

      <div aria-live="polite" className="visually-hidden">
        {reorderAnnouncement}
      </div>

      {/* Section Header (in Settings page) + Compact Active Model Quick Switcher */}
      {(!isModal || (activeProvider && activeProvider.models.length > 0)) && (
        <div className="flex flex-wrap items-start justify-between gap-3">
          {!isModal && (
            <div className="min-w-0">
              <h2 className="text-base font-bold tracking-tight">
                {t("aiSettings.listTitle")}
              </h2>
              <p
                className="mt-0.5 text-xs leading-relaxed"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("aiSettings.listSubtitle")}
              </p>
            </div>
          )}

          {/* Compact Active Model Quick Switcher (when configured) */}
          {activeProvider && activeProvider.models.length > 0 && (
            <div className="flex shrink-0 items-center gap-2">
              <label
                htmlFor={activeModelSelectId}
                className="text-[11px] font-medium"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("aiSettings.activeModelQuickLabel")}
              </label>
              <select
                id={activeModelSelectId}
                value={activeModelUid ?? activeProvider.models[0]?._uid ?? ""}
                onChange={(e) => {
                  const chosen = activeProvider.models.find(
                    (m) => m._uid === e.target.value,
                  );
                  if (chosen) handleSetActiveModel(activeProvider, chosen);
                }}
                className="fictil-input max-w-[220px] rounded-xl px-2.5 py-1.5 text-xs font-semibold"
              >
                {activeProvider.models.map((m) => (
                  <option key={m._uid} value={m._uid}>
                    {activeProvider.displayName || activeProvider.id} /{" "}
                    {m.displayName || m.id}
                  </option>
                ))}
              </select>
            </div>
          )}
        </div>
      )}

      {error && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
          style={{
            backgroundColor: "var(--fictil-danger-soft)",
            borderColor: "var(--fictil-danger)",
            color: "var(--fictil-danger)",
          }}
        >
          <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
          <span className="min-w-0 break-words">{error}</span>
        </div>
      )}

      {savedMsg && (
        <div
          role="status"
          className="flex items-center gap-2 rounded-xl border px-3.5 py-2.5 text-xs font-medium"
          style={{
            backgroundColor: "var(--fictil-sage-soft)",
            borderColor: "var(--fictil-sage)",
            color: "var(--fictil-sage)",
          }}
        >
          <CheckIcon className="h-4 w-4 shrink-0" />
          <span>{savedMsg}</span>
        </div>
      )}

      {/* 1. Zero-provider onboarding OR Clean Collapsed Provider Card List */}
      {providers.length === 0 ? (
        <div
          className="space-y-4 rounded-2xl border border-dashed p-5 text-center sm:p-6"
          style={{
            borderColor: "var(--fictil-border-strong)",
            backgroundColor: "var(--fictil-bg)",
          }}
        >
          <div className="mx-auto max-w-md space-y-1.5">
            <h3 className="text-base font-bold tracking-tight">
              {t("aiSettings.emptyProvidersTitle")}
            </h3>
            <p className="text-xs leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("aiSettings.emptyProvidersDesc")}
            </p>
          </div>

          <div className="space-y-2.5">
            <p className="text-[11px] font-semibold" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("aiSettings.emptyProvidersTemplatesLabel")}
            </p>
            <div className="flex flex-wrap items-center justify-center gap-2">
              {AI_PROVIDER_TEMPLATES.map((tpl) => (
                <button
                  key={tpl.templateId}
                  type="button"
                  onClick={() => handleAddFromTemplate(tpl.templateId)}
                  className="inline-flex min-h-9 items-center gap-2 rounded-xl border px-3 py-1.5 text-xs font-semibold transition hover:bg-[var(--fictil-surface-muted)]"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface)",
                    color: "var(--fictil-ink)",
                  }}
                >
                  <span>{tpl.displayName}</span>
                  <span
                    className="font-mono-tech rounded px-1.5 py-0.5 text-[10px]"
                    style={{
                      backgroundColor: "var(--fictil-surface-muted)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    {protocolShortBadge(tpl.protocol)}
                  </span>
                </button>
              ))}
              <button
                type="button"
                onClick={handleAddCustomProvider}
                className="inline-flex min-h-9 items-center gap-1.5 rounded-xl border border-dashed px-3 py-1.5 text-xs font-semibold transition hover:bg-[var(--fictil-accent-soft)]"
                style={{
                  borderColor: "var(--fictil-accent)",
                  backgroundColor: "var(--fictil-surface)",
                  color: "var(--fictil-accent)",
                }}
              >
                <PlusIcon className="h-3.5 w-3.5" />
                <span>{t("aiSettings.customProvider")}</span>
              </button>
            </div>
          </div>

          <div
            className="space-y-2.5 border-t pt-4"
            style={{ borderColor: "var(--fictil-border)" }}
          >
            <p className="text-[11px] font-semibold" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("aiSettings.emptyProvidersCliLabel")}
            </p>
            <div className="flex flex-wrap items-center justify-center gap-2">
              {AI_LOCAL_CLI_TEMPLATES.map((tpl) => {
                const detected = localCliStatuses[tpl.protocol];
                const cliReady =
                  Boolean(detected?.installed) &&
                  detected?.authStatus !== "unauthenticated";
                return (
                  <button
                    key={tpl.templateId}
                    type="button"
                    onClick={() => handleAddFromTemplate(tpl.templateId)}
                    className="inline-flex min-h-9 items-center gap-2 rounded-xl border px-3 py-1.5 text-xs font-semibold transition hover:bg-[var(--fictil-surface-muted)]"
                    style={{
                      borderColor: cliReady
                        ? "var(--fictil-sage)"
                        : "var(--fictil-border-strong)",
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-ink)",
                    }}
                  >
                    {detected && (
                      <span
                        aria-hidden="true"
                        className="h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: cliReady
                            ? "var(--fictil-sage)"
                            : "var(--fictil-amber)",
                          forcedColorAdjust: "none",
                        }}
                      />
                    )}
                    <span>{tpl.displayName}</span>
                    <span
                      className="font-mono-tech rounded px-1.5 py-0.5 text-[10px]"
                      style={{
                        backgroundColor: "var(--fictil-surface-muted)",
                        color: "var(--fictil-ink-muted)",
                      }}
                    >
                      {t("aiSettings.localCli.sectionBadge")}
                    </span>
                  </button>
                );
              })}
            </div>
          </div>
        </div>
      ) : (
        <div className="space-y-2.5">
          {providers.map((p) => {
            const isExpanded = selectedProvider?.id === p.id;
            const isActive = p.id === activeProviderId;
            const isCustom = !p.templateId;
            const isCli = isLocalCliProtocol(p.protocol);
            const cliStatus = isCli ? localCliStatuses[p.protocol] : undefined;
            const isLoopback = isOpenAiLoopbackUrl(p.protocol, p.baseUrl);
            const hasDraft = (keyDrafts[p.secretKeyName] ?? "").trim().length > 0;
            const hasKey = configuredKeys.includes(p.secretKeyName) || hasDraft;

            let dotColor = "var(--fictil-danger)";
            let statusText = t("aiSettings.statusKeyMissing");
            let statusColor = "var(--fictil-danger)";

            if (isCli) {
              if (cliStatus?.installed && cliStatus.authStatus === "authenticated") {
                dotColor = "var(--fictil-sage)";
                statusText = t("aiSettings.statusCliReady");
                statusColor = "var(--fictil-sage)";
              } else if (cliStatus?.installed && cliStatus.authStatus === "unknown") {
                dotColor = "var(--fictil-sage)";
                statusText = t("aiSettings.statusCliDetected");
                statusColor = "var(--fictil-ink-muted)";
              } else if (cliStatus?.installed) {
                dotColor = "var(--fictil-amber)";
                statusText = t("aiSettings.statusCliUnauth");
                statusColor = "var(--fictil-amber)";
              } else {
                dotColor = "var(--fictil-danger)";
                statusText = t("aiSettings.statusCliMissing");
                statusColor = "var(--fictil-danger)";
              }
            } else if (isLoopback) {
              dotColor = "var(--fictil-sage)";
              statusText = t("aiSettings.statusLoopback");
              statusColor = "var(--fictil-sage)";
            } else if (hasKey) {
              dotColor = "var(--fictil-sage)";
              statusText = t("aiSettings.statusConfigured");
              statusColor = "var(--fictil-sage)";
            }

            return (
              <div
                key={p.id}
                className="rounded-2xl border px-4 py-3 transition"
                style={{
                  borderColor: isExpanded
                    ? "var(--fictil-accent)"
                    : "var(--fictil-border)",
                  backgroundColor: isExpanded
                    ? "var(--fictil-bg)"
                    : "var(--fictil-surface)",
                }}
              >
                {/* Collapsed Single-Line Provider Header Row */}
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
                    <span className="truncate text-sm font-semibold">
                      {p.displayName || p.id}
                    </span>

                    {isCustom && (
                      <span
                        className="rounded-md border px-1.5 py-0.5 text-[10px] font-medium"
                        style={{
                          borderColor: "var(--fictil-border-strong)",
                          backgroundColor: "var(--fictil-surface-muted)",
                          color: "var(--fictil-ink-muted)",
                        }}
                      >
                        {t("aiSettings.customBadge")}
                      </span>
                    )}

                    {isCli && (
                      <span
                        className="rounded-md px-1.5 py-0.5 text-[10px] font-medium"
                        style={{
                          backgroundColor: "var(--fictil-surface-muted)",
                          color: "var(--fictil-ink-muted)",
                        }}
                      >
                        {t("aiSettings.localCli.sectionBadge")}
                      </span>
                    )}

                    {isActive && (
                      <span
                        className="rounded-full px-2 py-0.5 text-[10px] font-bold leading-none"
                        style={{
                          backgroundColor: "var(--fictil-accent-soft)",
                          color: "var(--fictil-accent)",
                        }}
                      >
                        {t("aiSettings.activeBadge")}
                      </span>
                    )}

                    <span className="inline-flex items-center gap-1.5 text-xs">
                      <span
                        aria-hidden="true"
                        className="h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: dotColor,
                          forcedColorAdjust: "none",
                        }}
                      />
                      <span style={{ color: statusColor }}>{statusText}</span>
                      {p.models.length > 0 && (
                        <span
                          className="text-[11px]"
                          style={{ color: "var(--fictil-ink-muted)" }}
                        >
                          · {t("aiSettings.catalogCount", { count: p.models.length })}
                        </span>
                      )}
                    </span>
                  </div>

                  {/* Right Row Actions: Set Active / Edit / Delete */}
                  <div className="flex shrink-0 items-center gap-1.5">
                    {!isActive && (
                      <button
                        type="button"
                        onClick={() => handleSetActiveProvider(p)}
                        className="min-h-8 rounded-lg px-2.5 py-1 text-xs font-medium transition hover:bg-[var(--fictil-accent-soft)]"
                        style={{ color: "var(--fictil-accent)" }}
                      >
                        {t("aiSettings.setAsActive")}
                      </button>
                    )}

                    <button
                      type="button"
                      aria-expanded={isExpanded}
                      aria-controls={`${formId}-panel-${p.id}`}
                      onClick={() => handleToggleExpandProvider(p.id)}
                      className="min-h-8 rounded-lg border px-3 py-1 text-xs font-semibold transition hover:bg-[var(--fictil-surface-muted)]"
                      style={{
                        borderColor: isExpanded
                          ? "var(--fictil-accent)"
                          : "var(--fictil-border-strong)",
                        backgroundColor: isExpanded
                          ? "var(--fictil-accent-soft)"
                          : "var(--fictil-surface)",
                        color: isExpanded
                          ? "var(--fictil-accent)"
                          : "var(--fictil-ink)",
                      }}
                    >
                      {isExpanded
                        ? t("aiSettings.collapseAction")
                        : t("aiSettings.editAction")}
                    </button>

                    <button
                      type="button"
                      aria-label={`${t("aiSettings.deleteShort")} ${p.displayName || p.id}`}
                      onClick={() =>
                        setConfirmDeleteProviderId((prev) =>
                          prev === p.id ? null : p.id,
                        )
                      }
                      className="min-h-8 rounded-lg px-2.5 py-1 text-xs font-medium transition hover:bg-[var(--fictil-danger-soft)]"
                      style={{ color: "var(--fictil-danger)" }}
                    >
                      {t("aiSettings.deleteShort")}
                    </button>
                  </div>
                </div>

                {/* Inline Delete Confirmation directly inside this card */}
                {confirmDeleteProviderId === p.id && (
                  <div
                    role="alert"
                    className="mt-3 flex flex-wrap items-center justify-between gap-3 rounded-xl border px-3.5 py-2.5 text-xs"
                    style={{
                      borderColor: "var(--fictil-danger)",
                      backgroundColor: "var(--fictil-danger-soft)",
                    }}
                  >
                    <span
                      className="min-w-0 flex-1"
                      style={{ color: "var(--fictil-danger)" }}
                    >
                      {t("aiSettings.deleteProviderConfirm", {
                        name: p.displayName || p.id,
                      })}
                    </span>
                    <div className="flex shrink-0 items-center gap-2">
                      <button
                        type="button"
                        onClick={() => setConfirmDeleteProviderId(null)}
                        className="min-h-8 rounded-lg border px-3 py-1 text-xs font-medium"
                        style={{
                          borderColor: "var(--fictil-border-strong)",
                          backgroundColor: "var(--fictil-surface)",
                          color: "var(--fictil-ink)",
                        }}
                      >
                        {t("common.cancel")}
                      </button>
                      <button
                        type="button"
                        onClick={() => handleConfirmDeleteProvider(p)}
                        className="min-h-8 rounded-lg px-3 py-1 text-xs font-semibold"
                        style={{
                          backgroundColor: "var(--fictil-danger)",
                          color: "var(--fictil-danger-ink)",
                        }}
                      >
                        {t("apps.actions.confirmDelete")}
                      </button>
                    </div>
                  </div>
                )}

                {/* On-Demand Expanded Configuration Panel */}
                {isExpanded && expandedEditorPanel}
              </div>
            );
          })}

          {/* Full-Width Dashed "+ Add Model Provider" Button & Inline Picker */}
          <div ref={addMenuRef} className="space-y-2.5 pt-1">
            <button
              ref={addBtnRef}
              type="button"
              aria-expanded={addMenuOpen}
              onClick={() => setAddMenuOpen((prev) => !prev)}
              className="flex min-h-11 w-full items-center justify-center gap-2 rounded-2xl border border-dashed px-4 py-2.5 text-xs font-semibold transition hover:bg-[var(--fictil-surface-muted)]"
              style={{
                borderColor: addMenuOpen
                  ? "var(--fictil-accent)"
                  : "var(--fictil-border-strong)",
                backgroundColor: "transparent",
                color: addMenuOpen ? "var(--fictil-accent)" : "var(--fictil-ink)",
              }}
            >
              <PlusIcon className="h-4 w-4 shrink-0" />
              <span>{t("aiSettings.addProviderFull")}</span>
            </button>

            {addMenuOpen && (
              <div
                className="space-y-3 rounded-2xl border p-4"
                style={{
                  borderColor: "var(--fictil-border-strong)",
                  backgroundColor: "var(--fictil-bg)",
                }}
              >
                <div className="space-y-2">
                  <p
                    className="text-[11px] font-semibold"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t("aiSettings.emptyProvidersTemplatesLabel")}
                  </p>
                  <div className="flex flex-wrap gap-2">
                    {AI_PROVIDER_TEMPLATES.map((tpl) => (
                      <button
                        key={tpl.templateId}
                        type="button"
                        onClick={() => handleAddFromTemplate(tpl.templateId)}
                        className="inline-flex min-h-9 items-center gap-2 rounded-xl border px-3 py-1.5 text-xs font-semibold transition hover:bg-[var(--fictil-surface-muted)]"
                        style={{
                          borderColor: "var(--fictil-border-strong)",
                          backgroundColor: "var(--fictil-surface)",
                          color: "var(--fictil-ink)",
                        }}
                      >
                        <span>{tpl.displayName}</span>
                        <span
                          className="font-mono-tech rounded px-1.5 py-0.5 text-[10px]"
                          style={{
                            backgroundColor: "var(--fictil-surface-muted)",
                            color: "var(--fictil-ink-muted)",
                          }}
                        >
                          {protocolShortBadge(tpl.protocol)}
                        </span>
                      </button>
                    ))}
                    <button
                      type="button"
                      onClick={handleAddCustomProvider}
                      className="inline-flex min-h-9 items-center gap-1.5 rounded-xl border border-dashed px-3 py-1.5 text-xs font-semibold transition hover:bg-[var(--fictil-accent-soft)]"
                      style={{
                        borderColor: "var(--fictil-accent)",
                        backgroundColor: "var(--fictil-surface)",
                        color: "var(--fictil-accent)",
                      }}
                    >
                      <PlusIcon className="h-3.5 w-3.5 shrink-0" />
                      <span>{t("aiSettings.customProvider")}</span>
                    </button>
                  </div>
                </div>

                <div
                  className="space-y-2 border-t pt-3"
                  style={{ borderColor: "var(--fictil-border)" }}
                >
                  <p
                    className="text-[11px] font-semibold"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t("aiSettings.emptyProvidersCliLabel")}
                  </p>
                  <div className="flex flex-wrap gap-2">
                    {AI_LOCAL_CLI_TEMPLATES.map((tpl) => {
                      const detected = localCliStatuses[tpl.protocol];
                      const cliReady =
                        Boolean(detected?.installed) &&
                        detected?.authStatus !== "unauthenticated";
                      return (
                        <button
                          key={tpl.templateId}
                          type="button"
                          onClick={() => handleAddFromTemplate(tpl.templateId)}
                          className="inline-flex min-h-9 items-center gap-2 rounded-xl border px-3 py-1.5 text-xs font-semibold transition hover:bg-[var(--fictil-surface-muted)]"
                          style={{
                            borderColor: cliReady
                              ? "var(--fictil-sage)"
                              : "var(--fictil-border-strong)",
                            backgroundColor: "var(--fictil-surface)",
                            color: "var(--fictil-ink)",
                          }}
                        >
                          {detected && (
                            <span
                              aria-hidden="true"
                              className="h-2 w-2 shrink-0 rounded-full"
                              style={{
                                backgroundColor: cliReady
                                  ? "var(--fictil-sage)"
                                  : "var(--fictil-amber)",
                                forcedColorAdjust: "none",
                              }}
                            />
                          )}
                          <span>{tpl.displayName}</span>
                          <span
                            className="font-mono-tech rounded px-1.5 py-0.5 text-[10px]"
                            style={{
                              backgroundColor: "var(--fictil-surface-muted)",
                              color: "var(--fictil-ink-muted)",
                            }}
                          >
                            {t("aiSettings.localCli.sectionBadge")}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              </div>
            )}
          </div>
        </div>
      )}
    </>
  );

  if (isModal) {
    return (
      <form onSubmit={handleSubmit} noValidate className="flex min-h-0 flex-1 flex-col">
        <div
          ref={bodyRef}
          className="fictil-scroll min-h-0 flex-1 space-y-5 overflow-y-auto px-5 py-5 sm:px-6"
        >
          {fields}
        </div>

        <div
          className="flex shrink-0 items-center justify-end gap-2.5 border-t px-5 py-3.5 sm:px-6"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface-muted)",
          }}
        >
          <button
            type="button"
            disabled={saving}
            onClick={onClose}
            className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
            }}
          >
            {t("common.close")}
          </button>
          <button
            type="submit"
            disabled={saving}
            className="min-h-10 rounded-xl px-5 py-2 text-sm font-semibold transition disabled:opacity-60"
            style={{
              backgroundColor: "var(--fictil-accent)",
              color: "var(--fictil-accent-ink)",
            }}
          >
            {saving ? t("aiSettings.saving") : t("aiSettings.save")}
          </button>
        </div>
      </form>
    );
  }

  return (
    <form onSubmit={handleSubmit} noValidate className="space-y-5">
      <div className="space-y-5">{fields}</div>
      {(selectedProvider !== null || hasUnsavedChanges) && (
        <div
          className="flex items-center justify-between gap-3 border-t pt-4"
          style={{ borderColor: "var(--fictil-border)" }}
        >
          <span
            className="text-xs font-medium"
            style={{
              color: hasUnsavedChanges
                ? "var(--fictil-amber)"
                : "var(--fictil-ink-muted)",
            }}
          >
            {hasUnsavedChanges ? t("aiSettings.unsavedHint") : ""}
          </span>
          <div className="flex items-center gap-2">
            {selectedProvider !== null && (
              <button
                type="button"
                disabled={saving}
                onClick={() => handleToggleExpandProvider(selectedProvider.id)}
                className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
                style={{
                  borderColor: "var(--fictil-border-strong)",
                  backgroundColor: "var(--fictil-surface)",
                }}
              >
                {t("aiSettings.collapseAction")}
              </button>
            )}
            <button
              type="submit"
              disabled={saving}
              className="min-h-10 rounded-xl px-5 py-2 text-sm font-semibold transition disabled:opacity-60"
              style={{
                backgroundColor: "var(--fictil-accent)",
                color: "var(--fictil-accent-ink)",
              }}
            >
              {saving ? t("aiSettings.saving") : t("aiSettings.save")}
            </button>
          </div>
        </div>
      )}
    </form>
  );
}
