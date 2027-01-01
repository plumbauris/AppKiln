import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";
import type { KeyboardEvent as ReactKeyboardEvent, SyntheticEvent } from "react";
import { useTranslation } from "react-i18next";
import { ApprovalCard } from "./ApprovalCard";
import {
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
  CloseIcon,
  HistoryIcon,
  RefreshIcon,
  SendIcon,
  SettingsIcon,
  SparkIcon,
  StopIcon,
  TrashIcon,
} from "./Icons";
import { StageOverlay } from "./StageOverlay";
import {
  buildAiConfigUpdate,
  normalizeAiConfigForUi,
  resolveActiveAiSelection,
} from "../lib/aiCatalog";
import {
  cancelStudioAssistantTurn,
  extractErrorMessage,
  getStudioAssistantSession,
  isDesktopRuntime,
  resetStudioAssistantSession,
  respondStudioAssistantApproval,
  saveSettings,
  sendStudioAssistantMessage,
} from "../lib/fictilApi";
import type {
  AppRecord,
  OnboardingPhase,
  Settings,
  StudioAssistantSessionSnapshot,
  StudioStartedJobRef,
} from "../lib/fictilApi";
import {
  buildStudioQuickPrompts,
  buildTroubleshootPrompt,
  shouldSubmitAssistantComposer,
} from "../lib/studioAssistant";

export interface StudioAssistantTroubleshootTrigger {
  seq: number;
  appId: string;
  phase?: OnboardingPhase["phase"];
}

export interface StudioAssistantPanelProps {
  open: boolean;
  apps: AppRecord[];
  appsLoaded?: boolean;
  activeJobs: Record<string, string>;
  lastPhases: Record<string, OnboardingPhase["phase"]>;
  settings: Settings;
  aiKeyConfigured: boolean;
  troubleshootTrigger: StudioAssistantTroubleshootTrigger | null;
  onClose: () => void;
  onOpenAiSettings: () => void;
  onSettingsChange: (next: Settings) => void;
  onStateMutated: (startedJob?: StudioStartedJobRef | null) => void;
  onStatusSummaryChange?: (summary: {
    running: boolean;
    pendingApproval: boolean;
  }) => void;
}

const WIDE_DESKTOP_QUERY = "(min-width: 1024px)";
const POLL_INTERVAL_MS = 300;
const AUTO_SCROLL_THRESHOLD_PX = 64;

function getInitialWideDesktop(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return true;
  }
  return window.matchMedia(WIDE_DESKTOP_QUERY).matches;
}

interface SubmitPromptOptions {
  focusedAppId?: string;
  attachDiagnostics?: boolean;
  clearComposer?: boolean;
}

export function StudioAssistantPanel({
  open,
  apps,
  appsLoaded = true,
  activeJobs,
  lastPhases,
  settings,
  aiKeyConfigured,
  troubleshootTrigger,
  onClose,
  onOpenAiSettings,
  onSettingsChange,
  onStateMutated,
  onStatusSummaryChange,
}: StudioAssistantPanelProps) {
  const { t, i18n } = useTranslation();
  const locale: "zh-CN" | "en" = i18n.language.startsWith("en")
    ? "en"
    : "zh-CN";
  const inDesktop = isDesktopRuntime();

  const [isWideDesktop, setIsWideDesktop] = useState<boolean>(
    getInitialWideDesktop,
  );
  const [session, setSession] = useState<StudioAssistantSessionSnapshot | null>(
    null,
  );
  const [initialLoaded, setInitialLoaded] = useState<boolean>(() => !inDesktop);
  const [focusedAppId, setFocusedAppId] = useState<string>("");
  const [draft, setDraft] = useState<string>("");
  const [sending, setSending] = useState<boolean>(false);
  const [cancelling, setCancelling] = useState<boolean>(false);
  const [resetting, setResetting] = useState<boolean>(false);
  const [savingModel, setSavingModel] = useState<boolean>(false);
  const [sessionError, setSessionError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [toolsManualOpen, setToolsManualOpen] = useState<boolean | null>(null);

  const mountedRef = useRef(true);
  const pollSeqRef = useRef(0);
  const mutationEpochRef = useRef(0);
  const lastMutationSeqRef = useRef<number | null>(null);
  const adoptedInitialFocusRef = useRef(false);
  const lastHandledTriggerSeqRef = useRef(0);
  const sendingRef = useRef(false);
  const savingModelRef = useRef(false);
  const prevOpenRef = useRef(open);
  const prevStatusRef = useRef<StudioAssistantSessionSnapshot["status"] | null>(
    null,
  );
  const prevHasToolErrorsRef = useRef(false);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const stickToBottomRef = useRef(true);
  const closeButtonRef = useRef<HTMLButtonElement | null>(null);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const missingKeyActionRef = useRef<HTMLButtonElement | null>(null);

  const onStateMutatedRef = useRef(onStateMutated);
  const onStatusSummaryChangeRef = useRef(onStatusSummaryChange);
  onStateMutatedRef.current = onStateMutated;
  onStatusSummaryChangeRef.current = onStatusSummaryChange;

  const titleId = useId();
  const modelSelectId = useId();
  const reasoningSelectId = useId();
  const focusSelectId = useId();
  const composerId = useId();

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Track responsive wide-desktop docked vs narrow overlay layout.
  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
      return;
    }
    const mql = window.matchMedia(WIDE_DESKTOP_QUERY);
    setIsWideDesktop(mql.matches);
    const handleChange = (event: MediaQueryListEvent) => {
      setIsWideDesktop(event.matches);
    };
    if (typeof mql.addEventListener === "function") {
      mql.addEventListener("change", handleChange);
      return () => mql.removeEventListener("change", handleChange);
    }
    return undefined;
  }, []);

  const applySnapshot = useCallback(
    (snap: StudioAssistantSessionSnapshot, options?: { resetSeq?: boolean }) => {
      setSession(snap);
      setSessionError(null);

      if (!adoptedInitialFocusRef.current) {
        adoptedInitialFocusRef.current = true;
        if (snap.focused_app_id) {
          setFocusedAppId((prev) => prev || snap.focused_app_id || "");
        }
      }

      if (options?.resetSeq || lastMutationSeqRef.current === null) {
        lastMutationSeqRef.current = snap.state_mutation_seq;
      } else if (snap.state_mutation_seq > lastMutationSeqRef.current) {
        lastMutationSeqRef.current = snap.state_mutation_seq;
        onStateMutatedRef.current(snap.last_started_job);
      }
    },
    [],
  );

  const syncSession = useCallback(async (): Promise<StudioAssistantSessionSnapshot | null> => {
    if (!inDesktop) {
      return null;
    }
    const pollSeq = ++pollSeqRef.current;
    const epochAtStart = mutationEpochRef.current;
    try {
      const snap = await getStudioAssistantSession();
      if (
        !mountedRef.current ||
        pollSeqRef.current !== pollSeq ||
        mutationEpochRef.current !== epochAtStart
      ) {
        return null;
      }
      applySnapshot(snap);
      return snap;
    } catch (err) {
      if (
        !mountedRef.current ||
        pollSeqRef.current !== pollSeq ||
        mutationEpochRef.current !== epochAtStart
      ) {
        return null;
      }
      setSessionError(
        `${t("studioAssistant.errors.loadFailed")}: ${extractErrorMessage(err)}`,
      );
      return null;
    }
  }, [applySnapshot, inDesktop, t]);

  // Initial fetch on mount so status badges stay accurate even when collapsed.
  useEffect(() => {
    if (!inDesktop) {
      setInitialLoaded(true);
      return;
    }
    let active = true;
    void syncSession().finally(() => {
      if (active && mountedRef.current) {
        setInitialLoaded(true);
      }
    });
    return () => {
      active = false;
    };
  }, [inDesktop, syncSession]);

  // Refresh whenever the panel flips from collapsed to open.
  useEffect(() => {
    const justOpened = open && !prevOpenRef.current;
    prevOpenRef.current = open;
    if (justOpened && inDesktop) {
      void syncSession();
    }
  }, [open, inDesktop, syncSession]);

  const status = session?.status ?? "idle";
  const pendingApproval = session?.pending_approval ?? null;
  const isBusy = status === "running" || status === "awaiting_approval";
  const hasPendingApproval =
    status === "awaiting_approval" || pendingApproval !== null;

  // Report live running / pending-approval summary to Studio header badge (even when collapsed).
  useEffect(() => {
    onStatusSummaryChangeRef.current?.({
      running: status === "running",
      pendingApproval: hasPendingApproval,
    });
  }, [status, hasPendingApproval]);

  // Poll at 300ms strictly while a turn is running or awaiting approval (even when collapsed).
  useEffect(() => {
    if (!inDesktop || !isBusy) {
      return;
    }
    let cancelled = false;
    let timer: number | undefined;

    const tick = async () => {
      await syncSession();
      if (cancelled || !mountedRef.current) {
        return;
      }
      timer = window.setTimeout(() => {
        void tick();
      }, POLL_INTERVAL_MS);
    };

    timer = window.setTimeout(() => {
      void tick();
    }, POLL_INTERVAL_MS);

    return () => {
      cancelled = true;
      if (timer !== undefined) {
        window.clearTimeout(timer);
      }
    };
  }, [inDesktop, isBusy, syncSession]);

  // Auto-clear focusedAppId if the app disappeared (e.g. uninstalled) while idle.
  useEffect(() => {
    if (!appsLoaded || !focusedAppId || isBusy || sending) {
      return;
    }
    if (!apps.some((app) => app.id === focusedAppId)) {
      setFocusedAppId("");
    }
  }, [apps, appsLoaded, focusedAppId, isBusy, sending]);

  // Reset manual tool-trace collapse state when a new run starts or errors appear.
  const toolActivities = session?.tool_activities ?? [];
  const hasToolErrors = toolActivities.some((item) => item.is_error);
  useEffect(() => {
    const startedRunning =
      status === "running" && prevStatusRef.current !== "running";
    const newToolError = hasToolErrors && !prevHasToolErrorsRef.current;
    if (startedRunning || newToolError) {
      setToolsManualOpen(null);
    }
    prevStatusRef.current = status;
    prevHasToolErrorsRef.current = hasToolErrors;
  }, [status, hasToolErrors]);

  const toolsExpanded =
    toolsManualOpen ?? (status === "running" || hasToolErrors);

  const handleToolsToggle = (event: SyntheticEvent<HTMLDetailsElement>) => {
    const nextOpen = event.currentTarget.open;
    if (nextOpen !== toolsExpanded) {
      setToolsManualOpen(nextOpen);
    }
  };

  // Auto-scroll conversation log when new output arrives and user is near bottom.
  useEffect(() => {
    if (!open) return;
    const el = scrollContainerRef.current;
    if (!el || !stickToBottomRef.current) return;
    el.scrollTop = el.scrollHeight;
  }, [
    open,
    isWideDesktop,
    session?.messages.length,
    session?.streaming_text,
    toolActivities.length,
    pendingApproval?.id,
  ]);

  const submitPrompt = useCallback(
    async (textToSend: string, options?: SubmitPromptOptions) => {
      const trimmed = textToSend.trim();
      if (!trimmed || !aiKeyConfigured || sendingRef.current) {
        return;
      }
      const nextFocusedId =
        options?.focusedAppId !== undefined
          ? options.focusedAppId
          : focusedAppId;

      sendingRef.current = true;
      setSending(true);
      setActionError(null);
      const actionEpoch = ++mutationEpochRef.current;

      try {
        const snap = await sendStudioAssistantMessage({
          prompt: trimmed,
          focusedAppId: nextFocusedId || null,
          attachDiagnostics: options?.attachDiagnostics ?? false,
          uiLanguage: locale,
        });
        if (!mountedRef.current) {
          return;
        }
        if (options?.clearComposer !== false) {
          setDraft("");
        }
        stickToBottomRef.current = true;
        if (mutationEpochRef.current === actionEpoch) {
          mutationEpochRef.current += 1;
          applySnapshot(snap);
        }
      } catch (err) {
        if (!mountedRef.current) {
          return;
        }
        setActionError(
          `${t("studioAssistant.errors.sendFailed")}: ${extractErrorMessage(err)}`,
        );
        if (mutationEpochRef.current === actionEpoch) {
          mutationEpochRef.current += 1;
        }
      } finally {
        sendingRef.current = false;
        if (mountedRef.current) {
          setSending(false);
        }
      }
    },
    [aiKeyConfigured, applySnapshot, focusedAppId, locale, t],
  );

  // Handle external troubleshoot requests (e.g. from AppCard / OnboardingDrawer).
  useEffect(() => {
    if (!initialLoaded || !troubleshootTrigger) {
      return;
    }
    if (troubleshootTrigger.seq <= lastHandledTriggerSeqRef.current) {
      return;
    }
    lastHandledTriggerSeqRef.current = troubleshootTrigger.seq;
    adoptedInitialFocusRef.current = true;
    setFocusedAppId(troubleshootTrigger.appId);
    setActionError(null);

    const targetApp = apps.find((a) => a.id === troubleshootTrigger.appId) ?? {
      id: troubleshootTrigger.appId,
      name: troubleshootTrigger.appId,
      state: "draft" as const,
    };
    const prompt = buildTroubleshootPrompt(
      targetApp,
      troubleshootTrigger.phase,
      locale,
    );

    if (!aiKeyConfigured) {
      setDraft(prompt);
      return;
    }
    if (isBusy || sendingRef.current) {
      setDraft(prompt);
      return;
    }
    void submitPrompt(prompt, {
      focusedAppId: troubleshootTrigger.appId,
      attachDiagnostics: true,
      clearComposer: false,
    });
  }, [
    aiKeyConfigured,
    apps,
    initialLoaded,
    isBusy,
    locale,
    submitPrompt,
    troubleshootTrigger,
  ]);

  const handleCancel = async () => {
    if (cancelling) return;
    setCancelling(true);
    setActionError(null);
    const actionEpoch = ++mutationEpochRef.current;
    try {
      const snap = await cancelStudioAssistantTurn();
      if (!mountedRef.current) {
        return;
      }
      if (mutationEpochRef.current === actionEpoch) {
        mutationEpochRef.current += 1;
        applySnapshot(snap);
      }
    } catch (err) {
      if (!mountedRef.current) {
        return;
      }
      setActionError(
        `${t("studioAssistant.errors.cancelFailed")}: ${extractErrorMessage(err)}`,
      );
      if (mutationEpochRef.current === actionEpoch) {
        mutationEpochRef.current += 1;
      }
    } finally {
      if (mountedRef.current) {
        setCancelling(false);
      }
    }
  };

  const handleReset = async () => {
    if (resetting) return;
    setResetting(true);
    setActionError(null);
    setToolsManualOpen(null);
    const actionEpoch = ++mutationEpochRef.current;
    try {
      const snap = await resetStudioAssistantSession(focusedAppId || null);
      if (!mountedRef.current) {
        return;
      }
      setDraft("");
      stickToBottomRef.current = true;
      if (mutationEpochRef.current === actionEpoch) {
        mutationEpochRef.current += 1;
        applySnapshot(snap);
      }
    } catch (err) {
      if (!mountedRef.current) {
        return;
      }
      setActionError(
        `${t("studioAssistant.errors.resetFailed")}: ${extractErrorMessage(err)}`,
      );
      if (mutationEpochRef.current === actionEpoch) {
        mutationEpochRef.current += 1;
      }
    } finally {
      if (mountedRef.current) {
        setResetting(false);
      }
    }
  };

  const handleModelSelectionChange = async (rawValue: string) => {
    if (savingModelRef.current || !rawValue) return;
    const sepIdx = rawValue.indexOf("::");
    if (sepIdx <= 0) return;
    const targetProviderId = rawValue.slice(0, sepIdx);
    const targetModelId = rawValue.slice(sepIdx + 2);
    if (!targetProviderId.trim() || !targetModelId.trim()) return;
    const currentNormalized = normalizeAiConfigForUi(settings.ai);
    const targetProvider = currentNormalized.providers.find(
      (p) => p.id === targetProviderId,
    );
    const targetModel = targetProvider?.models.find(
      (m) => m.id === targetModelId,
    );
    if (!targetProvider || !targetModel) return;

    const nextReasoningLevel =
      targetModel.reasoningEnabled && targetModel.reasoningLevels.length > 0
        ? currentNormalized.activeReasoningLevel &&
          targetModel.reasoningLevels.some(
            (opt) =>
              opt.level.toLowerCase() ===
              currentNormalized.activeReasoningLevel?.toLowerCase(),
          )
          ? currentNormalized.activeReasoningLevel
          : targetModel.reasoningLevels[0]?.level ?? null
        : null;

    savingModelRef.current = true;
    setSavingModel(true);
    setActionError(null);
    try {
      const payload = buildAiConfigUpdate(
        currentNormalized.providers,
        targetProvider.id,
        targetModel.id,
        nextReasoningLevel,
      );
      const saved = await saveSettings({ ai: payload });
      if (mountedRef.current) {
        onSettingsChange(saved);
      }
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      savingModelRef.current = false;
      if (mountedRef.current) {
        setSavingModel(false);
      }
    }
  };

  const handleReasoningLevelChange = async (nextLevel: string) => {
    if (savingModelRef.current) return;
    const currentNormalized = normalizeAiConfigForUi(settings.ai);
    if (!currentNormalized.activeProviderId || !currentNormalized.activeModelId) {
      return;
    }
    savingModelRef.current = true;
    setSavingModel(true);
    setActionError(null);
    try {
      const payload = buildAiConfigUpdate(
        currentNormalized.providers,
        currentNormalized.activeProviderId,
        currentNormalized.activeModelId,
        nextLevel || null,
      );
      const saved = await saveSettings({ ai: payload });
      if (mountedRef.current) {
        onSettingsChange(saved);
      }
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      savingModelRef.current = false;
      if (mountedRef.current) {
        setSavingModel(false);
      }
    }
  };

  const handleComposerKeyDown = (
    event: ReactKeyboardEvent<HTMLTextAreaElement>,
  ) => {
    if (
      shouldSubmitAssistantComposer({
        key: event.key,
        shiftKey: event.shiftKey,
        isComposing: event.nativeEvent.isComposing,
        altKey: event.altKey,
        ctrlKey: event.ctrlKey,
        metaKey: event.metaKey,
      })
    ) {
      event.preventDefault();
      if (!isBusy && aiKeyConfigured && draft.trim()) {
        void submitPrompt(draft);
      }
    }
  };

  const quickPrompts = useMemo(
    () => buildStudioQuickPrompts(apps, activeJobs, lastPhases, locale),
    [apps, activeJobs, lastPhases, locale],
  );

  const normalizedAi = useMemo(
    () => normalizeAiConfigForUi(settings.ai),
    [settings.ai],
  );
  const providersWithModels = useMemo(
    () => normalizedAi.providers.filter((p) => p.models.length > 0),
    [normalizedAi.providers],
  );
  const hasSelectableModels = providersWithModels.length > 0;
  const {
    provider: activeProvider,
    model: activeModel,
    reasoningLevel: activeReasoningLevel,
  } = useMemo(() => resolveActiveAiSelection(settings.ai), [settings.ai]);

  const activeReasoningValue =
    activeModel &&
    activeModel.reasoningEnabled &&
    activeModel.reasoningLevels.length > 0
      ? activeModel.reasoningLevels.find(
          (opt) =>
            opt.level.toLowerCase() ===
            (activeReasoningLevel ?? "").toLowerCase(),
        )?.level ?? activeModel.reasoningLevels[0].level
      : "";

  const focusedApp = apps.find((app) => app.id === focusedAppId) ?? null;
  const focusedAppName = focusedApp?.name ?? focusedAppId;

  const getAppStatusHint = (app: AppRecord): string => {
    if (activeJobs[app.id]) {
      return t("apps.status.importing");
    }
    const phase = lastPhases[app.id];
    if (phase === "failed") return t("apps.status.failed");
    if (phase === "cancelled") return t("apps.status.cancelled");
    if (phase === "unsupported") return t("apps.status.unsupported");
    if (app.state === "importing") return t("apps.status.incomplete");
    return t(`apps.state.${app.state}`);
  };

  if (!open) {
    return null;
  }

  const messages = session?.messages ?? [];
  const showEmptyState =
    messages.length === 0 &&
    !session?.streaming_text &&
    status !== "running" &&
    !pendingApproval;
  const insertToolsBeforeLastAssistant =
    !isBusy &&
    toolActivities.length > 0 &&
    messages.length > 0 &&
    messages[messages.length - 1].role === "assistant";
  const displayError = actionError ?? sessionError ?? session?.error ?? null;
  const isLocalError = actionError !== null || sessionError !== null;

  const toolActivityBlock =
    toolActivities.length > 0 ? (
      <details
        open={toolsExpanded}
        onToggle={handleToolsToggle}
        className="rounded-xl border px-3 py-2 text-xs"
        style={{
          backgroundColor: "var(--fictil-surface-muted)",
          borderColor: hasToolErrors
            ? "var(--fictil-danger)"
            : "var(--fictil-border)",
        }}
      >
        <summary className="fictil-summary flex min-h-7 items-center gap-1.5 text-[11px] font-semibold">
          <ChevronDownIcon className="fictil-chevron h-3.5 w-3.5 shrink-0" />
          {hasToolErrors && (
            <AlertIcon
              className="h-3.5 w-3.5 shrink-0"
              style={{ color: "var(--fictil-danger)" }}
            />
          )}
          <span>
            {hasToolErrors
              ? t("studioAssistant.tools.summaryError", {
                  count: toolActivities.length,
                })
              : t("studioAssistant.tools.summary", {
                  count: toolActivities.length,
                })}
          </span>
        </summary>
        <ul className="mt-2 max-h-44 space-y-1.5 overflow-y-auto">
          {toolActivities.map((item, idx) => (
            <li
              key={`${item.timestamp_ms}-${item.tool_name}-${idx}`}
              className="flex items-start gap-1.5 text-[11px]"
            >
              {item.is_error ? (
                <AlertIcon
                  className="mt-0.5 h-3.5 w-3.5 shrink-0"
                  style={{ color: "var(--fictil-danger)" }}
                />
              ) : (
                <CheckIcon
                  className="mt-0.5 h-3.5 w-3.5 shrink-0"
                  style={{ color: "var(--fictil-sage)" }}
                />
              )}
              <div className="min-w-0 flex-1 space-y-0.5">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span
                    className="font-mono-tech font-semibold"
                    style={{
                      color: item.is_error
                        ? "var(--fictil-danger)"
                        : "var(--fictil-ink)",
                    }}
                  >
                    {item.tool_name}
                  </span>
                  <span
                    className="rounded px-1.5 py-0.5 text-[10px] font-medium"
                    style={{
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    {item.target_app_id ||
                      t("studioAssistant.tools.globalTarget")}
                  </span>
                </div>
                <p
                  className="break-words leading-snug"
                  style={{
                    color: item.is_error
                      ? "var(--fictil-danger)"
                      : "var(--fictil-ink-muted)",
                  }}
                >
                  {item.summary}
                </p>
              </div>
            </li>
          ))}
        </ul>
      </details>
    ) : null;

  const statusBadgeStyle =
    status === "error"
      ? {
          backgroundColor: "var(--fictil-danger-soft)",
          color: "var(--fictil-danger)",
        }
      : status === "awaiting_approval"
        ? {
            backgroundColor: "var(--fictil-amber-soft)",
            color: "var(--fictil-amber)",
          }
        : {
            backgroundColor: "var(--fictil-accent-soft)",
            color: "var(--fictil-accent)",
          };

  const panelContent = (
    <div className="flex h-full min-h-0 flex-col">
      {/* Header & Compact Controls */}
      <div
        className="shrink-0 space-y-2 border-b px-3.5 py-2.5"
        style={{
          backgroundColor: "var(--fictil-surface)",
          borderColor: "var(--fictil-border)",
        }}
      >
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2">
            <span
              className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg"
              style={{
                backgroundColor: "var(--fictil-accent-soft)",
                color: "var(--fictil-accent)",
              }}
            >
              <SparkIcon className="h-4 w-4" />
            </span>
            <h2
              id={titleId}
              className="truncate text-sm font-bold leading-tight"
              style={{ color: "var(--fictil-ink)" }}
            >
              {t("studioAssistant.title")}
            </h2>
            {status !== "idle" && (
              <span
                className="inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-semibold leading-none"
                style={statusBadgeStyle}
              >
                {status === "running" && (
                  <span
                    aria-hidden="true"
                    className="h-1.5 w-1.5 rounded-full motion-safe:animate-pulse"
                    style={{ backgroundColor: "currentColor" }}
                  />
                )}
                {status === "awaiting_approval" && (
                  <AlertIcon className="h-3 w-3 shrink-0" />
                )}
                {status === "error" && (
                  <AlertIcon className="h-3 w-3 shrink-0" />
                )}
                <span>{t(`studioAssistant.status.${status}`)}</span>
              </span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              disabled={resetting}
              onClick={() => void handleReset()}
              aria-label={
                resetting
                  ? t("studioAssistant.resetting")
                  : t("studioAssistant.reset")
              }
              title={
                resetting
                  ? t("studioAssistant.resetting")
                  : t("studioAssistant.reset")
              }
              className="fictil-assistant-btn-subtle inline-flex min-h-9 min-w-9 items-center justify-center rounded-lg px-2 text-xs font-medium disabled:opacity-50"
            >
              {resetting ? (
                <RefreshIcon className="h-4 w-4 motion-safe:animate-spin" />
              ) : (
                <TrashIcon className="h-4 w-4" />
              )}
            </button>
            <button
              ref={closeButtonRef}
              type="button"
              onClick={onClose}
              aria-label={t("studioAssistant.close")}
              title={t("studioAssistant.close")}
              className="fictil-assistant-btn-subtle inline-flex min-h-9 min-w-9 items-center justify-center rounded-lg disabled:opacity-50"
            >
              <CloseIcon className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Compact AI Model & Reasoning Quick Switcher */}
        <div className="flex min-w-0 items-center gap-1.5">
          <label htmlFor={modelSelectId} className="visually-hidden">
            {t("studioAssistant.modelSwitcher.label")}
          </label>
          <select
            id={modelSelectId}
            disabled={isBusy || savingModel || !hasSelectableModels}
            value={
              activeProvider && activeModel
                ? `${activeProvider.id}::${activeModel.id}`
                : ""
            }
            onChange={(e) => void handleModelSelectionChange(e.target.value)}
            className="fictil-input min-h-9 min-w-0 flex-1 truncate rounded-lg px-2.5 py-1 text-xs font-medium disabled:opacity-60"
            style={{
              backgroundColor: "var(--fictil-bg)",
            }}
          >
            {(!activeProvider || !activeModel) && (
              <option value="" disabled={hasSelectableModels}>
                {t("studioAssistant.modelSwitcher.emptyOption")}
              </option>
            )}
            {hasSelectableModels &&
              providersWithModels.map((provider) => (
                <optgroup
                  key={provider.id}
                  label={provider.displayName || provider.id}
                >
                  {provider.models.map((model) => (
                    <option
                      key={`${provider.id}::${model.id}`}
                      value={`${provider.id}::${model.id}`}
                    >
                      {model.displayName || model.id}
                    </option>
                  ))}
                </optgroup>
              ))}
          </select>

          {activeModel &&
            activeModel.reasoningEnabled &&
            activeModel.reasoningLevels.length > 0 && (
              <>
                <label htmlFor={reasoningSelectId} className="visually-hidden">
                  {t("studioAssistant.modelSwitcher.reasoningLabel")}
                </label>
                <select
                  id={reasoningSelectId}
                  disabled={isBusy || savingModel}
                  value={activeReasoningValue}
                  onChange={(e) =>
                    void handleReasoningLevelChange(e.target.value)
                  }
                  className="fictil-input min-h-9 max-w-[116px] shrink-0 rounded-lg px-2 py-1 text-xs disabled:opacity-60"
                  style={{
                    backgroundColor: "var(--fictil-bg)",
                  }}
                >
                  {activeModel.reasoningLevels.map((opt) => (
                    <option key={opt.level} value={opt.level}>
                      {opt.level.toLowerCase() === "off"
                        ? t("studioAssistant.modelSwitcher.reasoningOff")
                        : opt.level}
                    </option>
                  ))}
                </select>
              </>
            )}
        </div>

        {/* Focused App Context Selector */}
        <div className="flex min-w-0 items-center gap-1.5">
          <label
            htmlFor={focusSelectId}
            className="shrink-0 text-[11px] font-semibold"
            style={{ color: "var(--fictil-ink-muted)" }}
          >
            {t("studioAssistant.focus.label")}
          </label>
          <select
            id={focusSelectId}
            disabled={isBusy}
            value={focusedAppId}
            title={
              focusedAppId
                ? t("studioAssistant.focus.chipLabel", {
                    name: focusedAppName,
                  })
                : undefined
            }
            onChange={(e) => {
              adoptedInitialFocusRef.current = true;
              setFocusedAppId(e.target.value);
            }}
            className={`fictil-input min-h-9 min-w-0 flex-1 truncate rounded-lg px-2.5 py-1 text-xs disabled:opacity-60 ${
              focusedAppId ? "font-semibold" : ""
            }`}
            style={{
              backgroundColor: focusedAppId
                ? "var(--fictil-accent-soft)"
                : "var(--fictil-bg)",
            }}
          >
            <option value="">{t("studioAssistant.focus.globalOption")}</option>
            {apps.map((app) => (
              <option key={app.id} value={app.id}>
                {`${app.name} · ${getAppStatusHint(app)}`}
              </option>
            ))}
          </select>
          {focusedAppId && (
            <button
              type="button"
              disabled={isBusy}
              aria-label={t("studioAssistant.focus.clear")}
              title={t("studioAssistant.focus.clear")}
              onClick={() => {
                adoptedInitialFocusRef.current = true;
                setFocusedAppId("");
              }}
              className="fictil-assistant-btn-subtle inline-flex min-h-9 min-w-9 shrink-0 items-center justify-center rounded-lg disabled:opacity-45"
            >
              <CloseIcon className="h-3.5 w-3.5" />
            </button>
          )}
        </div>
      </div>

      {/* Conversation Body */}
      <div
        ref={scrollContainerRef}
        onScroll={(event) => {
          const el = event.currentTarget;
          stickToBottomRef.current =
            el.scrollHeight - el.scrollTop - el.clientHeight <
            AUTO_SCROLL_THRESHOLD_PX;
        }}
        className="fictil-scroll flex-1 space-y-3 overflow-y-auto px-3.5 py-3"
        style={{ backgroundColor: "var(--fictil-bg)" }}
      >
        {/* Missing AI Key Guidance Banner */}
        {!aiKeyConfigured && (
          <section
            role="note"
            className="rounded-2xl border p-3.5"
            style={{
              backgroundColor: "var(--fictil-amber-soft)",
              borderColor: "var(--fictil-amber)",
            }}
          >
            <div className="flex items-start gap-2.5">
              <AlertIcon
                className="mt-0.5 h-4 w-4 shrink-0"
                style={{ color: "var(--fictil-amber)" }}
              />
              <div className="min-w-0 flex-1 space-y-2">
                <div>
                  <p
                    className="text-xs font-bold"
                    style={{ color: "var(--fictil-ink)" }}
                  >
                    {t("studioAssistant.missingKey.title")}
                  </p>
                  <p
                    className="mt-1 text-xs leading-relaxed"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t("studioAssistant.missingKey.body")}
                  </p>
                </div>
                <button
                  ref={missingKeyActionRef}
                  type="button"
                  onClick={onOpenAiSettings}
                  className="fictil-assistant-primary-btn inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold"
                >
                  <SettingsIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>{t("studioAssistant.missingKey.action")}</span>
                </button>
              </div>
            </div>
          </section>
        )}

        {/* Empty State & Quick Prompts */}
        {showEmptyState && (
          <div
            className="rounded-2xl border px-4 py-5"
            style={{
              backgroundColor: "var(--fictil-surface)",
              borderColor: "var(--fictil-border)",
            }}
          >
            <div className="flex items-center gap-2">
              <SparkIcon
                className="h-5 w-5 shrink-0"
                style={{ color: "var(--fictil-accent)" }}
              />
              <p
                className="text-sm font-semibold"
                style={{ color: "var(--fictil-ink)" }}
              >
                {t("studioAssistant.empty.title")}
              </p>
            </div>
            <p
              className="mt-1.5 text-xs leading-relaxed"
              style={{ color: "var(--fictil-ink-muted)" }}
            >
              {t("studioAssistant.empty.body")}
            </p>
            <div className="mt-3.5 space-y-1.5">
              <p
                className="text-[11px] font-semibold"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("studioAssistant.empty.quickPromptsLabel")}
              </p>
              <div className="flex flex-wrap gap-1.5">
                {quickPrompts.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    disabled={sending}
                    onClick={() => {
                      adoptedInitialFocusRef.current = true;
                      setFocusedAppId(item.focusedAppId ?? "");
                      if (!aiKeyConfigured) {
                        setDraft(item.prompt);
                        missingKeyActionRef.current?.focus();
                        return;
                      }
                      void submitPrompt(item.prompt, {
                        focusedAppId: item.focusedAppId ?? "",
                        attachDiagnostics: item.attachDiagnostics ?? false,
                        clearComposer: false,
                      });
                    }}
                    className="fictil-assistant-chip inline-flex min-h-9 items-center rounded-xl px-3 py-1.5 text-left text-xs font-medium disabled:opacity-50"
                  >
                    <span>{item.label}</span>
                  </button>
                ))}
              </div>
            </div>
          </div>
        )}

        {/* Messages (interleaving the latest turn's tool trace chronologically before the final assistant reply) */}
        {messages.map((msg, idx) => {
          const isUser = msg.role === "user";
          const showToolsBeforeThisMessage =
            insertToolsBeforeLastAssistant && idx === messages.length - 1;
          return (
            <div key={msg.id} className="space-y-3">
              {showToolsBeforeThisMessage && toolActivityBlock}
              <article
                className={`rounded-2xl border px-3 py-2.5 text-xs ${
                  isUser ? "ms-7" : "me-5"
                }`}
                style={
                  isUser
                    ? {
                        borderColor: "var(--fictil-accent)",
                        backgroundColor: "var(--fictil-accent-soft)",
                        color: "var(--fictil-ink)",
                      }
                    : {
                        borderColor: "var(--fictil-border)",
                        backgroundColor: "var(--fictil-surface)",
                        color: "var(--fictil-ink)",
                      }
                }
              >
                <div className="mb-1 flex flex-wrap items-center gap-1.5 text-[10px] font-semibold">
                  <span
                    style={{
                      color: isUser
                        ? "var(--fictil-accent)"
                        : "var(--fictil-ink-muted)",
                    }}
                  >
                    {isUser
                      ? t("studioAssistant.messages.roleUser")
                      : t("studioAssistant.messages.roleAssistant")}
                  </span>
                  {isUser && msg.focused_app_name && (
                    <span
                      className="rounded-full px-1.5 py-0.5 text-[10px] font-medium"
                      style={{
                        backgroundColor: "var(--fictil-surface)",
                        color: "var(--fictil-ink-muted)",
                      }}
                    >
                      {msg.focused_app_name}
                    </span>
                  )}
                </div>
                <p className="whitespace-pre-wrap break-words leading-relaxed">
                  {msg.text}
                </p>
              </article>
            </div>
          );
        })}

        {/* Active / Pending Turn Tool Activity Trace */}
        {!insertToolsBeforeLastAssistant && toolActivityBlock}

        {/* Live Streaming Assistant Output */}
        {status === "running" && session?.streaming_text && (
          <article
            aria-live="polite"
            className="me-5 rounded-2xl border px-3 py-2.5 text-xs"
            style={{
              borderColor: "var(--fictil-accent)",
              backgroundColor: "var(--fictil-surface)",
              color: "var(--fictil-ink)",
            }}
          >
            <div
              className="mb-1 flex items-center gap-1.5 text-[10px] font-semibold"
              style={{ color: "var(--fictil-accent)" }}
            >
              <span
                aria-hidden="true"
                className="h-2 w-2 rounded-full motion-safe:animate-pulse"
                style={{ backgroundColor: "var(--fictil-accent)" }}
              />
              <span>{t("studioAssistant.messages.streaming")}</span>
            </div>
            <p className="whitespace-pre-wrap break-words leading-relaxed">
              {session.streaming_text}
            </p>
          </article>
        )}

        {/* Working placeholder before first streaming delta */}
        {status === "running" &&
          !session?.streaming_text &&
          !pendingApproval && (
            <div
              role="status"
              className="me-5 flex items-center gap-2 rounded-2xl border px-3 py-2.5 text-xs"
              style={{
                borderColor: "var(--fictil-border)",
                backgroundColor: "var(--fictil-surface)",
                color: "var(--fictil-ink-muted)",
              }}
            >
              <RefreshIcon
                className="h-3.5 w-3.5 shrink-0 motion-safe:animate-spin"
                style={{ color: "var(--fictil-accent)" }}
              />
              <span>{t("studioAssistant.messages.thinking")}</span>
            </div>
          )}

        {/* Inline Approval Card */}
        {pendingApproval && (
          <ApprovalCard
            request={pendingApproval}
            onSubmitDecision={async (decision) => {
              await respondStudioAssistantApproval(pendingApproval.id, decision);
            }}
            onResolved={() => {
              void syncSession();
            }}
          />
        )}

        {/* Auto-Saved Safety Snapshots Chip */}
        {session && session.last_snapshots.length > 0 && (
          <div className="flex flex-wrap items-center gap-1.5">
            <span
              className="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] font-medium"
              style={{
                backgroundColor: "var(--fictil-sage-soft)",
                borderColor: "var(--fictil-sage)",
                color: "var(--fictil-sage)",
              }}
            >
              <HistoryIcon className="h-3.5 w-3.5 shrink-0" />
              <span>
                {t("studioAssistant.snapshots.saved", {
                  count: session.last_snapshots.length,
                })}
              </span>
            </span>
          </div>
        )}

        {/* Session / Action Error Banner */}
        {displayError && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-xl border px-3 py-2.5 text-xs"
            style={{
              borderColor: "var(--fictil-danger)",
              backgroundColor: "var(--fictil-danger-soft)",
              color: "var(--fictil-danger)",
            }}
          >
            <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            <div className="min-w-0 flex-1 space-y-1.5">
              <p className="break-words leading-snug">{displayError}</p>
              {!aiKeyConfigured && (
                <button
                  type="button"
                  onClick={onOpenAiSettings}
                  className="inline-flex min-h-7 items-center gap-1 text-[11px] font-semibold underline"
                  style={{ color: "var(--fictil-danger)" }}
                >
                  <SettingsIcon className="h-3 w-3 shrink-0" />
                  <span>{t("studioAssistant.errors.openSettings")}</span>
                </button>
              )}
            </div>
            {isLocalError && (
              <button
                type="button"
                aria-label={t("studioAssistant.errors.dismiss")}
                onClick={() => {
                  if (actionError) {
                    setActionError(null);
                  } else {
                    setSessionError(null);
                  }
                }}
                className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded"
                style={{ color: "var(--fictil-danger)" }}
              >
                <CloseIcon className="h-3.5 w-3.5" />
              </button>
            )}
          </div>
        )}
      </div>

      {/* Bottom Composer */}
      <form
        onSubmit={(event) => {
          event.preventDefault();
          void submitPrompt(draft);
        }}
        className="shrink-0 border-t px-3.5 py-3"
        style={{
          backgroundColor: "var(--fictil-surface)",
          borderColor: "var(--fictil-border)",
        }}
      >
        <div className="flex items-end gap-2">
          <label htmlFor={composerId} className="visually-hidden">
            {t("studioAssistant.composer.label")}
          </label>
          <textarea
            ref={composerRef}
            id={composerId}
            rows={2}
            value={draft}
            disabled={sending}
            placeholder={
              focusedAppId
                ? t("studioAssistant.composer.placeholderFocused", {
                    name: focusedAppName,
                  })
                : t("studioAssistant.composer.placeholderGlobal")
            }
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={handleComposerKeyDown}
            className="fictil-input min-h-[52px] flex-1 resize-none rounded-xl px-3 py-2 text-xs leading-relaxed"
          />
          {isBusy ? (
            <button
              type="button"
              disabled={cancelling}
              onClick={() => void handleCancel()}
              className="inline-flex min-h-[52px] shrink-0 items-center justify-center gap-1 rounded-xl border px-3 text-xs font-semibold transition disabled:opacity-60"
              style={{
                borderColor: "var(--fictil-danger)",
                backgroundColor: "var(--fictil-surface)",
                color: "var(--fictil-danger)",
              }}
            >
              <StopIcon className="h-3.5 w-3.5 shrink-0" />
              <span>
                {cancelling
                  ? t("studioAssistant.composer.stopping")
                  : t("studioAssistant.composer.stop")}
              </span>
            </button>
          ) : (
            <button
              type="submit"
              disabled={sending || !draft.trim() || !aiKeyConfigured}
              className="fictil-assistant-primary-btn inline-flex min-h-[52px] shrink-0 items-center justify-center gap-1 rounded-xl px-3.5 text-xs font-semibold disabled:opacity-50"
            >
              {sending ? (
                <RefreshIcon className="h-3.5 w-3.5 shrink-0 motion-safe:animate-spin" />
              ) : (
                <SendIcon className="h-3.5 w-3.5 shrink-0" />
              )}
              <span>
                {sending
                  ? t("studioAssistant.composer.sending")
                  : t("studioAssistant.composer.send")}
              </span>
            </button>
          )}
        </div>
      </form>
    </div>
  );

  if (isWideDesktop) {
    return (
      <aside
        aria-label={t("studioAssistant.panelAria")}
        className="fictil-assistant-pane flex h-full w-[390px] xl:w-[420px] shrink-0 flex-col border-l overflow-hidden"
      >
        {panelContent}
      </aside>
    );
  }

  return (
    <StageOverlay
      open
      variant="drawer"
      onClose={onClose}
      lightDismiss
      labelledBy={titleId}
      initialFocusRef={closeButtonRef}
      panelClassName="fictil-assistant-pane fictil-assistant-drawer"
    >
      {panelContent}
    </StageOverlay>
  );
}
