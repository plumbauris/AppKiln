import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { KeyboardEvent, PointerEvent as ReactPointerEvent } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useTranslation } from "react-i18next";
import { ApprovalCard } from "../components/ApprovalCard";
import {
  AlertIcon,
  CameraIcon,
  CheckIcon,
  ChevronDownIcon,
  CloseIcon,
  CrosshairIcon,
  HammerIcon,
  HistoryIcon,
  MessageIcon,
  PinIcon,
  RefreshIcon,
  SendIcon,
  SparkIcon,
  SquareIcon,
  StopIcon,
} from "../components/Icons";
import { ScreenshotAnnotator } from "../components/ScreenshotAnnotator";
import { SnapshotTimeline } from "../components/SnapshotTimeline";
import {
  buildAiConfigUpdate,
  normalizeAiConfigForUi,
  resolveActiveAiSelection,
} from "../lib/aiCatalog";
import {
  cancelCompanionTurn,
  captureAppScreenshot,
  closeCompanionWindow,
  extractErrorMessage,
  formatPickedElementSummary,
  getAppBrowserErrors,
  getCompanionSession,
  getCompanionWindowState,
  getSettings,
  isDesktopRuntime,
  listAppSnapshots,
  respondCompanionApproval,
  saveSettings,
  sendCompanionMessage,
  setCompanionPinned,
  setElementPickMode,
  stripDataUrlPrefix,
  triggerAppRebuild,
} from "../lib/fictilApi";
import type {
  AiConfig,
  BrowserErrorEntry,
  CompanionSessionSnapshot,
  PickedElementInfo,
  ScreenshotCaptureResult,
  Settings,
} from "../lib/fictilApi";

type CompanionTab = "chat" | "timeline";

interface CompanionPanelProps {
  appId: string;
  standalone?: boolean;
}

const INTERACTIVE_TARGET_SELECTOR =
  "button, a, input, textarea, select, [role='button']";

function pickedElementKey(el: PickedElementInfo): string {
  return `${el.selector}|${el.tag_name}|${el.text}|${el.rect.x},${el.rect.y}`;
}

export function CompanionPanel({
  appId,
  standalone = false,
}: CompanionPanelProps) {
  const { t } = useTranslation();

  const [session, setSession] = useState<CompanionSessionSnapshot | null>(null);
  const [pinned, setPinned] = useState(true);
  const [autoTiled, setAutoTiled] = useState(false);
  const [tab, setTab] = useState<CompanionTab>("chat");
  const [snapshotCount, setSnapshotCount] = useState(0);
  const [timelineRefreshToken, setTimelineRefreshToken] = useState(0);

  // Screenshot & annotation state
  const [baseCapture, setBaseCapture] = useState<ScreenshotCaptureResult | null>(null);
  const [annotatedBase64, setAnnotatedBase64] = useState<string | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [annotatorOpen, setAnnotatorOpen] = useState(false);

  // Element pick & error logs state
  const [pickMode, setPickMode] = useState(false);
  const [pickSupported, setPickSupported] = useState(true);
  const [pickedElement, setPickedElement] = useState<PickedElementInfo | null>(null);
  const [browserErrors, setBrowserErrors] = useState<BrowserErrorEntry[]>([]);
  const [errorsExpanded, setErrorsExpanded] = useState(false);
  const [includeLogs, setIncludeLogs] = useState(true);

  // Composer & actions state
  const [prompt, setPrompt] = useState("");
  const [sending, setSending] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [rebuilding, setRebuilding] = useState(false);
  const [aiSettings, setAiSettings] = useState<AiConfig | undefined>(undefined);
  const [switchingModel, setSwitchingModel] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [sessionError, setSessionError] = useState<string | null>(null);
  const [statusNotice, setStatusNotice] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const switchingModelRef = useRef(false);
  const activeAppIdRef = useRef(appId);
  const settingsSeqRef = useRef(0);
  const sessionSeqRef = useRef(0);
  const snapshotSeqRef = useRef(0);
  const errorsClearSeqRef = useRef(0);
  const dismissedElementKeyRef = useRef<string | null>(null);
  const lastSeenElementKeyRef = useRef<string | null>(null);
  const chatScrollRef = useRef<HTMLDivElement | null>(null);
  const stickToBottomRef = useRef(true);
  const chatTabRef = useRef<HTMLButtonElement | null>(null);
  const timelineTabRef = useRef<HTMLButtonElement | null>(null);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const prevStatusRef = useRef<string | null>(null);

  activeAppIdRef.current = appId;

  const chatTabId = useId();
  const timelineTabId = useId();
  const chatPanelId = useId();
  const timelinePanelId = useId();
  const composerId = useId();

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Load AI settings and keep live-synced with Studio via `fictil://settings-updated`.
  useEffect(() => {
    if (!isDesktopRuntime()) return;
    let active = true;
    let unlisten: (() => void) | null = null;
    const seq = ++settingsSeqRef.current;

    void getSettings()
      .then((loaded) => {
        if (
          active &&
          mountedRef.current &&
          settingsSeqRef.current === seq &&
          loaded?.ai
        ) {
          setAiSettings(loaded.ai);
        }
      })
      .catch(() => {});

    void listen<Settings>("fictil://settings-updated", (event) => {
      if (active && mountedRef.current && event.payload?.ai) {
        settingsSeqRef.current += 1;
        setAiSettings(event.payload.ai);
      }
    })
      .then((fn) => {
        if (!active) fn();
        else unlisten = fn;
      })
      .catch(() => {});

    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  // Reset per-app state and invalidate in-flight requests if appId changes in standalone window reuse.
  useEffect(() => {
    activeAppIdRef.current = appId;
    sessionSeqRef.current += 1;
    snapshotSeqRef.current += 1;
    errorsClearSeqRef.current += 1;
    setSession(null);
    setBaseCapture(null);
    setAnnotatedBase64(null);
    setPickMode(false);
    setPickSupported(true);
    setPickedElement(null);
    setBrowserErrors([]);
    setErrorsExpanded(false);
    setPrompt("");
    setActionError(null);
    setSessionError(null);
    setStatusNotice(null);
    setSnapshotCount(0);
    setTimelineRefreshToken(0);
    dismissedElementKeyRef.current = null;
    lastSeenElementKeyRef.current = null;
    prevStatusRef.current = null;
  }, [appId]);

  const syncSession = useCallback(async (): Promise<CompanionSessionSnapshot | null> => {
    const reqAppId = appId;
    const seq = ++sessionSeqRef.current;
    const isStale = () =>
      !mountedRef.current ||
      activeAppIdRef.current !== reqAppId ||
      sessionSeqRef.current !== seq;
    try {
      const snap = await getCompanionSession(reqAppId);
      if (isStale()) return null;
      setSessionError(null);
      setSession(snap);
      if (snap.kind === "native_gui") {
        setPickSupported(false);
      }

      if (snap.picked_element) {
        const key = pickedElementKey(snap.picked_element);
        if (key !== lastSeenElementKeyRef.current) {
          lastSeenElementKeyRef.current = key;
          if (key !== dismissedElementKeyRef.current) {
            setPickedElement(snap.picked_element);
            setPickMode(false);
          }
        }
      }

      if (Array.isArray(snap.browser_errors)) {
        setBrowserErrors(snap.browser_errors);
      }

      // Refresh snapshot count when a turn transitions back to idle.
      if (
        prevStatusRef.current &&
        prevStatusRef.current !== "idle" &&
        snap.status === "idle"
      ) {
        setTimelineRefreshToken((n) => n + 1);
      }
      prevStatusRef.current = snap.status;

      return snap;
    } catch (err) {
      if (isStale()) return null;
      setSessionError(
        `${t("companion.chat.sessionLoadFailed")}: ${extractErrorMessage(err)}`,
      );
      return null;
    }
  }, [appId, t]);

  // Initial window pin state + snapshot count.
  useEffect(() => {
    let cancelled = false;
    if (standalone) {
      void getCompanionWindowState()
        .then((winState) => {
          if (!cancelled && mountedRef.current) {
            setPinned(winState.pinned);
            setAutoTiled(Boolean(winState.auto_tiled));
          }
        })
        .catch(() => {});
    }
    const reqAppId = appId;
    const seq = ++snapshotSeqRef.current;
    void listAppSnapshots(reqAppId)
      .then((list) => {
        if (
          !cancelled &&
          mountedRef.current &&
          activeAppIdRef.current === reqAppId &&
          snapshotSeqRef.current === seq
        ) {
          setSnapshotCount(list.length);
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [appId, standalone]);

  // Adaptive polling for live streaming chat, approvals, picked elements, and browser errors.
  // `get_companion_session` is the single source of truth for polled `browser_errors`.
  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;
    const reqAppId = appId;

    const tick = async () => {
      const snap = await syncSession();
      if (cancelled || activeAppIdRef.current !== reqAppId) return;
      const busyStatus =
        snap?.status === "running" ||
        snap?.status === "awaiting_approval" ||
        snap?.status === "rebuilding";
      timer = window.setTimeout(() => {
        void tick();
      }, busyStatus ? 900 : 2500);
    };

    void tick();
    return () => {
      cancelled = true;
      if (timer !== undefined) {
        window.clearTimeout(timer);
      }
    };
  }, [appId, syncSession]);

  // Auto-scroll chat log when stick-to-bottom is active.
  useEffect(() => {
    if (tab !== "chat") return;
    const el = chatScrollRef.current;
    if (!el || !stickToBottomRef.current) return;
    el.scrollTop = el.scrollHeight;
  }, [tab, session?.messages.length, session?.streaming_text, session?.pending_approval]);

  function handleHeaderPointerDown(event: ReactPointerEvent<HTMLElement>) {
    if (!standalone || pinned || event.button !== 0) return;
    const target = event.target;
    if (target instanceof Element && target.closest(INTERACTIVE_TARGET_SELECTOR)) {
      return;
    }
    void getCurrentWindow().startDragging().catch(() => {});
  }

  async function handleTogglePin() {
    if (!standalone) return;
    const nextPinned = !pinned;
    setActionError(null);
    try {
      const updated = await setCompanionPinned(nextPinned);
      setPinned(updated.pinned);
      setAutoTiled(Boolean(updated.auto_tiled));
    } catch (err) {
      setActionError(extractErrorMessage(err));
    }
  }

  async function handleCloseWindow() {
    if (!standalone) return;
    try {
      await closeCompanionWindow();
    } catch (err) {
      setActionError(extractErrorMessage(err));
    }
  }

  async function handleCapture() {
    setActionError(null);
    setCapturing(true);
    try {
      const capture = await captureAppScreenshot(appId);
      if (!mountedRef.current) return;
      setBaseCapture({
        ...capture,
        png_base64: stripDataUrlPrefix(capture.png_base64),
      });
      setAnnotatedBase64(null);
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setCapturing(false);
      }
    }
  }

  async function handleTogglePickMode() {
    if (session?.kind === "native_gui" || !pickSupported) return;
    const next = !pickMode;
    setActionError(null);
    try {
      const res = await setElementPickMode(appId, next);
      if (!mountedRef.current) return;
      setPickSupported(res.supported);
      setPickMode(res.supported ? next : false);
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    }
  }

  function handleDismissPicked() {
    if (pickedElement) {
      dismissedElementKeyRef.current = pickedElementKey(pickedElement);
    }
    setPickedElement(null);
  }

  async function handleClearErrors() {
    const reqAppId = appId;
    const clearSeq = ++errorsClearSeqRef.current;
    // Invalidate any in-flight syncSession started before clearing errors.
    sessionSeqRef.current += 1;
    setActionError(null);
    try {
      await getAppBrowserErrors(reqAppId, true);
      if (
        !mountedRef.current ||
        activeAppIdRef.current !== reqAppId ||
        errorsClearSeqRef.current !== clearSeq
      ) {
        return;
      }
      // Also invalidate polls that began while the clear IPC was in flight.
      sessionSeqRef.current += 1;
      setBrowserErrors([]);
    } catch (err) {
      if (
        mountedRef.current &&
        activeAppIdRef.current === reqAppId &&
        errorsClearSeqRef.current === clearSeq
      ) {
        setActionError(extractErrorMessage(err));
      }
    }
  }

  const handleCloseAnnotator = useCallback(() => {
    setAnnotatorOpen(false);
  }, []);

  const handleApplyAnnotation = useCallback((resultBase64: string) => {
    setAnnotatedBase64(stripDataUrlPrefix(resultBase64));
  }, []);

  async function submitPrompt(
    textToSend: string,
    options?: { clearComposer?: boolean },
  ) {
    const trimmed = textToSend.trim();
    const hasAttachedShot = Boolean(annotatedBase64 || baseCapture?.png_base64);
    const activeMod = resolveActiveAiSelection(aiSettings).model;
    const isVisionBlocked = Boolean(
      activeMod && !activeMod.inputs.image && hasAttachedShot,
    );
    if (!trimmed || sending || isVisionBlocked) return;
    setActionError(null);
    setStatusNotice(null);
    setSending(true);
    const activeShot = annotatedBase64 ?? baseCapture?.png_base64 ?? null;
    try {
      await sendCompanionMessage({
        appId,
        prompt: trimmed,
        screenshotPngBase64: activeShot ? stripDataUrlPrefix(activeShot) : null,
        pickedElement,
        includeLogs,
      });
      if (!mountedRef.current) return;
      if (options?.clearComposer !== false) {
        setPrompt("");
      }
      setBaseCapture(null);
      setAnnotatedBase64(null);
      setAnnotatorOpen(false);
      stickToBottomRef.current = true;
      await syncSession();
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setSending(false);
      }
    }
  }

  async function handleCancelTurn() {
    setActionError(null);
    setCancelling(true);
    try {
      await cancelCompanionTurn(appId);
      await syncSession();
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setCancelling(false);
      }
    }
  }

  async function handleRebuildStatic() {
    setActionError(null);
    setStatusNotice(null);
    setRebuilding(true);
    try {
      const outcome = await triggerAppRebuild(appId);
      if (!mountedRef.current) return;
      if (outcome.status === "switched_to_static") {
        setStatusNotice(t("companion.chat.rebuildSuccess"));
      }
      await syncSession();
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setRebuilding(false);
      }
    }
  }

  function handleTabKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.key === "ArrowRight" || event.key === "ArrowLeft" || event.key === "Home" || event.key === "End") {
      event.preventDefault();
      const next: CompanionTab =
        event.key === "Home"
          ? "chat"
          : event.key === "End"
            ? "timeline"
            : tab === "chat"
              ? "timeline"
              : "chat";
      setTab(next);
      (next === "chat" ? chatTabRef.current : timelineTabRef.current)?.focus();
    }
  }

  function handleComposerKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "Enter" && (!event.shiftKey || event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      void submitPrompt(prompt);
    }
  }

  async function handleModelSelectionChange(rawValue: string) {
    if (switchingModelRef.current || !aiSettings || !rawValue) return;
    const sepIdx = rawValue.indexOf("::");
    if (sepIdx <= 0) return;
    const targetProviderId = rawValue.slice(0, sepIdx);
    const targetModelId = rawValue.slice(sepIdx + 2);
    if (!targetProviderId.trim() || !targetModelId.trim()) return;
    const currentNormalized = normalizeAiConfigForUi(aiSettings);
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

    switchingModelRef.current = true;
    setSwitchingModel(true);
    setActionError(null);
    try {
      const payload = buildAiConfigUpdate(
        currentNormalized.providers,
        targetProvider.id,
        targetModel.id,
        nextReasoningLevel,
      );
      const saved = await saveSettings({ ai: payload });
      settingsSeqRef.current += 1;
      if (mountedRef.current && saved?.ai) {
        setAiSettings(saved.ai);
      }
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      switchingModelRef.current = false;
      if (mountedRef.current) {
        setSwitchingModel(false);
      }
    }
  }

  async function handleReasoningLevelChange(nextLevel: string) {
    if (switchingModelRef.current || !aiSettings) return;
    const currentNormalized = normalizeAiConfigForUi(aiSettings);
    if (!currentNormalized.activeProviderId || !currentNormalized.activeModelId) {
      return;
    }
    switchingModelRef.current = true;
    setSwitchingModel(true);
    setActionError(null);
    try {
      const payload = buildAiConfigUpdate(
        currentNormalized.providers,
        currentNormalized.activeProviderId,
        currentNormalized.activeModelId,
        nextLevel || null,
      );
      const saved = await saveSettings({ ai: payload });
      settingsSeqRef.current += 1;
      if (mountedRef.current && saved?.ai) {
        setAiSettings(saved.ai);
      }
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
      }
    } finally {
      switchingModelRef.current = false;
      if (mountedRef.current) {
        setSwitchingModel(false);
      }
    }
  }

  const isBusy =
    session?.status === "running" ||
    session?.status === "awaiting_approval" ||
    session?.status === "rebuilding";
  const displayScreenshot = annotatedBase64 ?? baseCapture?.png_base64 ?? null;
  const pickDisabled = session?.kind === "native_gui" || !pickSupported;

  const normalizedAi = normalizeAiConfigForUi(aiSettings);
  const providersWithModels = normalizedAi.providers.filter(
    (p) => p.models.length > 0,
  );
  const hasSelectableModels = providersWithModels.length > 0;
  const {
    provider: activeProvider,
    model: activeModel,
    reasoningLevel: activeReasoningLevel,
  } = resolveActiveAiSelection(aiSettings);
  const hasAttachedScreenshot = Boolean(displayScreenshot);
  const visionBlocked = Boolean(
    activeModel && !activeModel.inputs.image && hasAttachedScreenshot,
  );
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

  return (
    <div
      className={`flex flex-col ${
        standalone
          ? "h-dvh w-full overflow-hidden border"
          : "mx-auto h-[min(760px,calc(100dvh-7rem))] max-w-[460px] overflow-hidden rounded-2xl border shadow-lg"
      }`}
      style={{
        backgroundColor: "var(--fictil-bg)",
        borderColor: "var(--fictil-border)",
      }}
    >
      {/* 1. Top Draggable Bar */}
      <header
        onPointerDown={handleHeaderPointerDown}
        title={standalone && !pinned ? t("companion.header.dragHint") : undefined}
        className={`fictil-drag-strip relative z-50 flex shrink-0 items-center justify-between gap-2 border-b px-3 py-2.5 ${
          standalone && !pinned ? "cursor-grab active:cursor-grabbing" : ""
        }`}
        style={{
          backgroundColor: "var(--fictil-surface)",
          borderColor: "var(--fictil-border)",
        }}
      >
        <div className="flex min-w-0 items-center gap-2">
          <div
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg"
            style={{
              backgroundColor: "var(--fictil-accent-soft)",
              color: "var(--fictil-accent)",
            }}
          >
            <SparkIcon className="h-4 w-4" />
          </div>
          <div className="min-w-0">
            <h1 className="truncate text-xs font-bold leading-tight">
              {session?.app_name || appId}
            </h1>
            <div className="mt-0.5 flex flex-wrap items-center gap-1">
              {session && (
                <span
                  className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold leading-none"
                  style={
                    session.serve_mode === "dev_server"
                      ? {
                          backgroundColor: "var(--fictil-amber-soft)",
                          color: "var(--fictil-amber)",
                        }
                      : {
                          backgroundColor: "var(--fictil-surface-muted)",
                          color: "var(--fictil-ink-muted)",
                        }
                  }
                >
                  {t(`companion.serveMode.${session.serve_mode}`)}
                </span>
              )}
              {session && (
                <span
                  className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold leading-none"
                  style={
                    session.status === "error"
                      ? {
                          backgroundColor: "var(--fictil-danger-soft)",
                          color: "var(--fictil-danger)",
                        }
                      : session.status === "awaiting_approval"
                        ? {
                            backgroundColor: "var(--fictil-amber-soft)",
                            color: "var(--fictil-amber)",
                          }
                        : session.status === "running" || session.status === "rebuilding"
                          ? {
                              backgroundColor: "var(--fictil-accent-soft)",
                              color: "var(--fictil-accent)",
                            }
                          : {
                              backgroundColor: "var(--fictil-sage-soft)",
                              color: "var(--fictil-sage)",
                            }
                  }
                >
                  {t(`companion.status.${session.status}`)}
                </span>
              )}
              {standalone && autoTiled && (
                <span
                  className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold leading-none"
                  style={{
                    backgroundColor: "var(--fictil-accent-soft)",
                    color: "var(--fictil-accent)",
                  }}
                >
                  {t("companion.header.autoTiled")}
                </span>
              )}
            </div>
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          {standalone && (
            <button
              type="button"
              aria-pressed={pinned}
              aria-label={pinned ? t("companion.header.unpin") : t("companion.header.pin")}
              title={pinned ? t("companion.header.pinned") : t("companion.header.unpinned")}
              onClick={() => void handleTogglePin()}
              className="inline-flex h-8 w-8 items-center justify-center rounded-lg border transition"
              style={
                pinned
                  ? {
                      borderColor: "var(--fictil-accent)",
                      backgroundColor: "var(--fictil-accent-soft)",
                      color: "var(--fictil-accent)",
                    }
                  : {
                      borderColor: "var(--fictil-border)",
                      backgroundColor: "var(--fictil-surface-muted)",
                      color: "var(--fictil-ink-muted)",
                    }
              }
            >
              <PinIcon filled={pinned} className="h-3.5 w-3.5" />
            </button>
          )}
          {standalone && (
            <button
              type="button"
              aria-label={t("companion.header.close")}
              title={t("companion.header.close")}
              onClick={() => void handleCloseWindow()}
              className="inline-flex h-8 w-8 items-center justify-center rounded-lg border transition"
              style={{
                borderColor: "var(--fictil-border)",
                backgroundColor: "var(--fictil-surface-muted)",
                color: "var(--fictil-ink)",
              }}
            >
              <CloseIcon className="h-3.5 w-3.5" />
            </button>
          )}
        </div>
      </header>

      {/* Stage below draggable Companion header */}
      <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
        <div
          id={standalone ? "fictil-main-content" : undefined}
          className="flex min-h-0 flex-1 flex-col overflow-hidden"
        >
      {/* 2. Context Preview Strip */}
      <section
        className="shrink-0 space-y-2 border-b px-3 py-2.5"
        style={{
          backgroundColor: "var(--fictil-surface)",
          borderColor: "var(--fictil-border)",
        }}
      >
        <div className="flex items-start gap-2.5">
          {/* Thumbnail */}
          <div
            className="relative flex h-14 w-20 shrink-0 items-center justify-center overflow-hidden rounded-lg border"
            style={{
              borderColor: annotatedBase64 ? "var(--fictil-danger)" : "var(--fictil-border)",
              backgroundColor: "var(--fictil-surface-muted)",
            }}
          >
            {displayScreenshot ? (
              <img
                src={`data:image/png;base64,${displayScreenshot}`}
                alt={t("companion.context.screenshotAlt")}
                className="h-full w-full object-cover"
              />
            ) : (
              <CameraIcon className="h-4 w-4" style={{ color: "var(--fictil-ink-muted)" }} />
            )}
            {displayScreenshot && (
              <button
                type="button"
                aria-label={t("companion.context.clearScreenshot")}
                title={t("companion.context.clearScreenshot")}
                onClick={() => {
                  setBaseCapture(null);
                  setAnnotatedBase64(null);
                  setAnnotatorOpen(false);
                }}
                className="absolute top-0.5 right-0.5 inline-flex h-5 w-5 items-center justify-center rounded-full border shadow-sm transition"
                style={{
                  borderColor: "var(--fictil-border-strong)",
                  backgroundColor: "var(--fictil-surface)",
                  color: "var(--fictil-ink)",
                }}
              >
                <CloseIcon className="h-3 w-3" />
              </button>
            )}
            {annotatedBase64 && (
              <span
                className="absolute inset-x-0 bottom-0 px-1 py-0.5 text-center text-[9px] font-bold"
                style={{
                  backgroundColor: "var(--fictil-danger)",
                  color: "var(--fictil-danger-ink)",
                }}
              >
                {t("companion.context.annotatedBadge")}
              </span>
            )}
          </div>

          {/* Action buttons */}
          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
            <button
              type="button"
              disabled={capturing}
              onClick={() => void handleCapture()}
              className="inline-flex min-h-7 items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-semibold transition disabled:opacity-60"
              style={{
                borderColor: "var(--fictil-border-strong)",
                backgroundColor: "var(--fictil-surface-muted)",
              }}
            >
              {capturing ? (
                <RefreshIcon className="h-3 w-3 motion-safe:animate-spin" />
              ) : (
                <CameraIcon className="h-3 w-3" />
              )}
              <span>
                {capturing
                  ? t("companion.context.capturing")
                  : t("companion.context.capture")}
              </span>
            </button>

            <button
              type="button"
              disabled={!baseCapture}
              onClick={() => setAnnotatorOpen(true)}
              className="inline-flex min-h-7 items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-semibold transition disabled:opacity-50"
              style={
                annotatedBase64
                  ? {
                      borderColor: "var(--fictil-danger)",
                      backgroundColor: "var(--fictil-danger-soft)",
                      color: "var(--fictil-danger)",
                    }
                  : {
                      borderColor: "var(--fictil-border-strong)",
                      backgroundColor: "var(--fictil-surface)",
                    }
              }
            >
              <SquareIcon className="h-3 w-3" />
              <span>{t("companion.context.annotate")}</span>
            </button>

            <button
              type="button"
              aria-pressed={pickMode}
              disabled={pickDisabled}
              title={pickDisabled ? t("companion.context.pickUnsupported") : undefined}
              onClick={() => void handleTogglePickMode()}
              className="inline-flex min-h-7 items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-semibold transition disabled:cursor-not-allowed disabled:opacity-50"
              style={
                pickMode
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
              <CrosshairIcon className="h-3 w-3" />
              <span>
                {pickMode
                  ? t("companion.context.pickingActive")
                  : t("companion.context.pickElement")}
              </span>
            </button>

            <button
              type="button"
              aria-expanded={errorsExpanded}
              onClick={() => setErrorsExpanded((prev) => !prev)}
              className="inline-flex min-h-7 items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-semibold transition"
              style={{
                borderColor:
                  browserErrors.length > 0 ? "var(--fictil-danger)" : "var(--fictil-border)",
                backgroundColor:
                  browserErrors.length > 0
                    ? "var(--fictil-danger-soft)"
                    : "var(--fictil-surface)",
                color:
                  browserErrors.length > 0 ? "var(--fictil-danger)" : "var(--fictil-ink-muted)",
              }}
            >
              {browserErrors.length > 0 && (
                <span
                  className="h-1.5 w-1.5 rounded-full"
                  style={{ backgroundColor: "var(--fictil-danger)" }}
                  aria-hidden="true"
                />
              )}
              <span>{t("companion.context.errorsButton")}</span>
              <span className="font-mono-tech">{browserErrors.length}</span>
            </button>

            {annotatedBase64 && (
              <button
                type="button"
                onClick={() => setAnnotatedBase64(null)}
                className="text-[10px] font-medium underline"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("companion.context.clearAnnotation")}
              </button>
            )}
          </div>
        </div>

        {/* Picked element removable chip (strictly plain JSX text) */}
        {pickedElement && (
          <div
            className="flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-[11px]"
            style={{
              borderColor: "var(--fictil-accent)",
              backgroundColor: "var(--fictil-accent-soft)",
            }}
          >
            <div className="min-w-0 flex-1">
              <span className="font-semibold" style={{ color: "var(--fictil-accent)" }}>
                {t("companion.context.pickedLabel")}:
              </span>{" "}
              <span
                className="font-mono-tech break-all"
                title={formatPickedElementSummary(pickedElement, 120)}
              >
                {formatPickedElementSummary(pickedElement, 48)}
              </span>
            </div>
            <button
              type="button"
              aria-label={t("companion.context.clearPicked")}
              onClick={handleDismissPicked}
              className="shrink-0 rounded p-0.5"
              style={{ color: "var(--fictil-ink-muted)" }}
            >
              <CloseIcon className="h-3.5 w-3.5" />
            </button>
          </div>
        )}

        {/* Collapsible browser/network errors drawer */}
        {errorsExpanded && (
          <div
            className="space-y-2 rounded-xl border p-2.5 text-[11px]"
            style={{
              borderColor: "var(--fictil-border)",
              backgroundColor: "var(--fictil-surface-muted)",
            }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <label className="flex cursor-pointer items-center gap-1.5 font-medium">
                <input
                  type="checkbox"
                  checked={includeLogs}
                  onChange={(e) => setIncludeLogs(e.target.checked)}
                  className="fictil-accent-check h-3.5 w-3.5"
                />
                <span>{t("companion.context.includeLogs")}</span>
              </label>
              {browserErrors.length > 0 && (
                <button
                  type="button"
                  onClick={() => void handleClearErrors()}
                  className="font-semibold"
                  style={{ color: "var(--fictil-danger)" }}
                >
                  {t("companion.context.clearErrors")}
                </button>
              )}
            </div>

            {browserErrors.length === 0 ? (
              <p style={{ color: "var(--fictil-ink-muted)" }}>
                {t("companion.context.errorsEmpty")}
              </p>
            ) : (
              <ul className="max-h-32 space-y-1.5 overflow-y-auto">
                {browserErrors.map((err, idx) => (
                  <li
                    key={`${err.timestamp_ms}-${idx}`}
                    className="rounded-lg border px-2 py-1.5"
                    style={{
                      borderColor: "var(--fictil-border)",
                      backgroundColor: "var(--fictil-surface)",
                    }}
                  >
                    <div className="flex items-center gap-1.5">
                      <span
                        className="rounded px-1 py-0.5 text-[9px] font-bold uppercase"
                        style={{
                          backgroundColor: "var(--fictil-danger-soft)",
                          color: "var(--fictil-danger)",
                        }}
                      >
                        {t(`companion.context.errorKinds.${err.kind}`)}
                      </span>
                      {err.status !== null && (
                        <span className="font-mono-tech text-[10px] font-semibold">
                          HTTP {err.status}
                        </span>
                      )}
                      {err.source && (
                        <span
                          className="font-mono-tech truncate text-[10px]"
                          style={{ color: "var(--fictil-ink-muted)" }}
                          title={err.source}
                        >
                          {err.source}
                        </span>
                      )}
                    </div>
                    <p className="font-mono-tech mt-1 break-words whitespace-pre-wrap text-[11px]">
                      {err.message}
                    </p>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </section>

      {/* 3. Tab Switcher */}
      <div
        role="tablist"
        aria-label={t("companion.tabs.ariaLabel")}
        onKeyDown={handleTabKeyDown}
        className="flex shrink-0 border-b px-3"
        style={{
          backgroundColor: "var(--fictil-surface)",
          borderColor: "var(--fictil-border)",
        }}
      >
        <button
          ref={chatTabRef}
          id={chatTabId}
          type="button"
          role="tab"
          aria-selected={tab === "chat"}
          aria-controls={chatPanelId}
          tabIndex={tab === "chat" ? 0 : -1}
          onClick={() => setTab("chat")}
          className="fictil-tab inline-flex min-h-9 items-center gap-1.5 px-3 py-2 text-xs font-semibold"
        >
          <MessageIcon className="h-3.5 w-3.5" />
          <span>{t("companion.tabs.chat")}</span>
        </button>
        <button
          ref={timelineTabRef}
          id={timelineTabId}
          type="button"
          role="tab"
          aria-selected={tab === "timeline"}
          aria-controls={timelinePanelId}
          tabIndex={tab === "timeline" ? 0 : -1}
          onClick={() => setTab("timeline")}
          className="fictil-tab inline-flex min-h-9 items-center gap-1.5 px-3 py-2 text-xs font-semibold"
        >
          <HistoryIcon className="h-3.5 w-3.5" />
          <span>{t("companion.tabs.timeline")}</span>
          {snapshotCount > 0 && (
            <span
              className="font-mono-tech rounded-full px-1.5 py-0.5 text-[10px] leading-none"
              style={{
                backgroundColor: "var(--fictil-surface-muted)",
                color: "var(--fictil-ink-muted)",
              }}
            >
              {snapshotCount}
            </span>
          )}
        </button>
      </div>

      {/* 4. Panel Body */}
      <div
        id={chatPanelId}
        role="tabpanel"
        aria-labelledby={chatTabId}
        hidden={tab !== "chat"}
        className="flex min-h-0 flex-1 flex-col"
      >
        <div
          ref={chatScrollRef}
          onScroll={(e) => {
            const el = e.currentTarget;
            stickToBottomRef.current =
              el.scrollHeight - el.scrollTop - el.clientHeight <= 48;
          }}
          className="min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-3"
        >
          {/* Build-Error Fallback Banner */}
          {session?.rebuild_warning && (
            <section
              role="alert"
              className="space-y-2 rounded-xl border p-3 text-xs"
              style={{
                borderColor: "var(--fictil-amber)",
                backgroundColor: "var(--fictil-amber-soft)",
              }}
            >
              <div className="flex items-start gap-2">
                <AlertIcon
                  className="mt-0.5 h-4 w-4 shrink-0"
                  style={{ color: "var(--fictil-amber)" }}
                />
                <div className="min-w-0 flex-1">
                  <p className="font-semibold" style={{ color: "var(--fictil-amber)" }}>
                    {t("companion.chat.rebuildWarningTitle")}
                  </p>
                  <p className="font-mono-tech mt-1 max-h-24 overflow-auto break-words whitespace-pre-wrap text-[11px]">
                    {session.rebuild_warning}
                  </p>
                </div>
              </div>
              <button
                type="button"
                disabled={isBusy || sending}
                onClick={() =>
                  void submitPrompt(
                    t("companion.chat.fixBuildPrompt", {
                      error: session.rebuild_warning,
                    }),
                    { clearComposer: false },
                  )
                }
                className="inline-flex min-h-8 items-center gap-1.5 rounded-lg px-3 py-1.5 text-[11px] font-semibold transition disabled:opacity-60"
                style={{
                  backgroundColor: "var(--fictil-accent)",
                  color: "var(--fictil-accent-ink)",
                }}
              >
                <HammerIcon className="h-3.5 w-3.5" />
                <span>{t("companion.chat.fixBuildCta")}</span>
              </button>
            </section>
          )}

          {/* Dev-server rebuild banner */}
          {session &&
            session.kind === "web" &&
            session.serve_mode === "dev_server" &&
            !session.rebuild_warning && (
              <div
                className="flex items-center justify-between gap-2 rounded-xl border px-3 py-2 text-[11px]"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface)",
                }}
              >
                <div className="min-w-0">
                  <p className="font-semibold">{t("companion.chat.rebuildBannerTitle")}</p>
                  <p className="mt-0.5" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("companion.chat.rebuildBannerBody")}
                  </p>
                </div>
                <button
                  type="button"
                  disabled={rebuilding || isBusy}
                  onClick={() => void handleRebuildStatic()}
                  className="inline-flex min-h-8 shrink-0 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold transition disabled:opacity-55"
                  style={{
                    backgroundColor: "var(--fictil-accent-soft)",
                    color: "var(--fictil-accent)",
                  }}
                >
                  {rebuilding ? (
                    <RefreshIcon className="h-3 w-3 motion-safe:animate-spin" />
                  ) : (
                    <HammerIcon className="h-3 w-3" />
                  )}
                  <span>
                    {rebuilding
                      ? t("companion.chat.rebuilding")
                      : t("companion.chat.rebuildAction")}
                  </span>
                </button>
              </div>
            )}

          {statusNotice && (
            <div
              role="status"
              className="flex items-center gap-1.5 rounded-xl border px-3 py-2 text-xs font-medium"
              style={{
                borderColor: "var(--fictil-sage)",
                backgroundColor: "var(--fictil-sage-soft)",
                color: "var(--fictil-sage)",
              }}
            >
              <CheckIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{statusNotice}</span>
            </div>
          )}

          {/* Empty state */}
          {(!session || session.messages.length === 0) &&
            !session?.streaming_text &&
            !session?.pending_approval && (
              <div
                className="rounded-2xl border px-4 py-7 text-center"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface)",
                }}
              >
                <SparkIcon
                  className="mx-auto h-6 w-6"
                  style={{ color: "var(--fictil-accent)" }}
                />
                <p className="mt-2.5 text-sm font-semibold">
                  {t("companion.chat.emptyTitle")}
                </p>
                <p
                  className="mt-1 text-xs leading-relaxed"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("companion.chat.emptyBody")}
                </p>
              </div>
            )}

          {/* Messages */}
          {session?.messages.map((msg) => {
            const isUser = msg.role === "user";
            return (
              <article
                key={msg.id}
                className={`rounded-2xl border px-3 py-2.5 text-xs ${
                  isUser ? "ms-6" : "me-4"
                }`}
                style={
                  isUser
                    ? {
                        borderColor: "var(--fictil-accent)",
                        backgroundColor: "var(--fictil-accent-soft)",
                      }
                    : {
                        borderColor: "var(--fictil-border)",
                        backgroundColor: "var(--fictil-surface)",
                      }
                }
              >
                <div className="mb-1 flex flex-wrap items-center gap-1.5 text-[10px] font-semibold">
                  <span style={{ color: isUser ? "var(--fictil-accent)" : "var(--fictil-ink-muted)" }}>
                    {isUser
                      ? t("companion.chat.roleUser")
                      : msg.role === "assistant"
                        ? t("companion.chat.roleAssistant")
                        : t("companion.chat.roleSystem")}
                  </span>
                  {msg.has_screenshot && (
                    <span
                      className="inline-flex items-center gap-0.5 rounded-full px-1.5 py-0.5 text-[9px]"
                      style={{
                        backgroundColor: "var(--fictil-surface)",
                        color: "var(--fictil-ink-muted)",
                      }}
                    >
                      <CameraIcon className="h-2.5 w-2.5" />
                      <span>{t("companion.chat.attachedScreenshot")}</span>
                    </span>
                  )}
                </div>
                {msg.picked_element && (
                  <p
                    className="font-mono-tech mb-1.5 break-all rounded-md px-2 py-1 text-[10px]"
                    style={{
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    {formatPickedElementSummary(msg.picked_element, 60)}
                  </p>
                )}
                <p className="whitespace-pre-wrap break-words leading-relaxed">
                  {msg.text}
                </p>
              </article>
            );
          })}

          {/* Collapsible Tool Activities */}
          {session && session.tool_activities.length > 0 && (
            <details
              className="rounded-xl border px-3 py-2 text-xs"
              style={{
                borderColor: "var(--fictil-border)",
                backgroundColor: "var(--fictil-surface-muted)",
              }}
            >
              <summary className="fictil-summary flex items-center gap-1.5 text-[11px] font-semibold">
                <ChevronDownIcon className="fictil-chevron h-3.5 w-3.5 shrink-0" />
                <span>
                  {t("companion.chat.toolsToggle", {
                    count: session.tool_activities.length,
                  })}
                </span>
              </summary>
              <ul className="mt-2 max-h-36 space-y-1 overflow-y-auto">
                {session.tool_activities.map((item, idx) => (
                  <li
                    key={`${item.timestamp_ms}-${idx}`}
                    className="flex items-start gap-1.5 text-[11px]"
                    style={{
                      color: item.is_error ? "var(--fictil-danger)" : "var(--fictil-ink)",
                    }}
                  >
                    <span className="font-mono-tech shrink-0 font-semibold">
                      {item.tool_name}
                    </span>
                    <span
                      className="min-w-0 break-words"
                      style={{
                        color: item.is_error ? "var(--fictil-danger)" : "var(--fictil-ink-muted)",
                      }}
                    >
                      {item.summary}
                    </span>
                  </li>
                ))}
              </ul>
            </details>
          )}

          {/* Streaming assistant bubble */}
          {session?.streaming_text && (
            <article
              aria-live="polite"
              className="me-4 rounded-2xl border px-3 py-2.5 text-xs"
              style={{
                borderColor: "var(--fictil-accent)",
                backgroundColor: "var(--fictil-surface)",
              }}
            >
              <p
                className="mb-1 flex items-center gap-1.5 text-[10px] font-semibold"
                style={{ color: "var(--fictil-accent)" }}
              >
                <RefreshIcon className="h-3 w-3 motion-safe:animate-spin" />
                <span>{t("companion.chat.roleAssistant")}</span>
              </p>
              <p className="whitespace-pre-wrap break-words leading-relaxed">
                {session.streaming_text}
              </p>
            </article>
          )}

          {/* Inline Yellow ApprovalCard */}
          {session?.pending_approval && (() => {
            const pendingApproval = session.pending_approval;
            return (
              <ApprovalCard
                request={pendingApproval}
                onSubmitDecision={async (decision) => {
                  await respondCompanionApproval(
                    appId,
                    pendingApproval.id,
                    decision,
                  );
                }}
                onResolved={() => {
                  void syncSession();
                }}
              />
            );
          })()}

          {/* Session error banner */}
          {session?.error && (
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
              <span className="min-w-0 flex-1 break-words">{session.error}</span>
            </div>
          )}
        </div>

        {/* Bottom Prompt Composer */}
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void submitPrompt(prompt);
          }}
          className="shrink-0 border-t px-3 py-2.5"
          style={{
            backgroundColor: "var(--fictil-surface)",
            borderColor: "var(--fictil-border)",
          }}
        >
          {session?.has_uncommitted_edits && (
            <div className="mb-1.5 flex items-center justify-between gap-2">
              <span
                className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                style={{
                  backgroundColor: "var(--fictil-amber-soft)",
                  color: "var(--fictil-amber)",
                }}
              >
                {t("companion.chat.uncommittedBadge")}
              </span>
              {session.kind === "web" && session.serve_mode === "dev_server" && (
                <button
                  type="button"
                  disabled={rebuilding || isBusy}
                  onClick={() => void handleRebuildStatic()}
                  className="text-[10px] font-semibold underline disabled:opacity-50"
                  style={{ color: "var(--fictil-accent)" }}
                >
                  {rebuilding
                    ? t("companion.chat.rebuilding")
                    : t("companion.chat.rebuildAction")}
                </button>
              )}
            </div>
          )}

          <div className="min-h-5">
            {(actionError ?? sessionError) && (
              <p
                role="alert"
                className="mb-1 flex items-center gap-1 text-[11px] font-medium"
                style={{ color: "var(--fictil-danger)" }}
              >
                <AlertIcon className="h-3 w-3 shrink-0" />
                <span className="min-w-0 flex-1 break-words">
                  {actionError ?? sessionError}
                </span>
                <button
                  type="button"
                  aria-label={t("common.close")}
                  onClick={() => {
                    if (actionError) {
                      setActionError(null);
                    } else {
                      setSessionError(null);
                    }
                  }}
                  className="shrink-0 rounded p-0.5"
                >
                  <CloseIcon className="h-3 w-3" />
                </button>
              </p>
            )}
          </div>

          {visionBlocked && (
            <div
              role="alert"
              className="mb-2 flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-[11px]"
              style={{
                borderColor: "var(--fictil-amber)",
                backgroundColor: "var(--fictil-amber-soft)",
                color: "var(--fictil-amber)",
              }}
            >
              <div className="flex min-w-0 items-start gap-1.5">
                <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                <span className="min-w-0 break-words">
                  {t("companion.modelSwitcher.visionDisabledHint", {
                    model: activeModel?.displayName || activeModel?.id || "",
                  })}
                </span>
              </div>
              <button
                type="button"
                onClick={() => {
                  setBaseCapture(null);
                  setAnnotatedBase64(null);
                  setAnnotatorOpen(false);
                }}
                className="shrink-0 rounded-md border px-2 py-0.5 text-[10px] font-semibold transition hover:bg-[var(--fictil-surface)]"
                style={{
                  borderColor: "var(--fictil-amber)",
                  backgroundColor: "var(--fictil-surface)",
                  color: "var(--fictil-amber)",
                }}
              >
                {t("companion.modelSwitcher.removeScreenshot")}
              </button>
            </div>
          )}

          {/* Compact Model & Reasoning Quick Switcher */}
          <div className="mb-2 flex min-w-0 items-center gap-1.5">
            <select
              aria-label={t("companion.modelSwitcher.label")}
              disabled={isBusy || switchingModel || !aiSettings || !hasSelectableModels}
              value={
                activeProvider && activeModel
                  ? `${activeProvider.id}::${activeModel.id}`
                  : ""
              }
              onChange={(e) => void handleModelSelectionChange(e.target.value)}
              className="fictil-input min-w-0 flex-1 truncate rounded-lg px-2 py-1 text-[11px] font-medium disabled:opacity-60"
              style={{
                borderColor: "var(--fictil-border)",
                backgroundColor: "var(--fictil-bg)",
              }}
            >
              {(!activeProvider || !activeModel) && (
                <option value="" disabled={hasSelectableModels}>
                  {t("companion.modelSwitcher.emptyOption")}
                </option>
              )}
              {hasSelectableModels &&
                providersWithModels.map((p) => (
                  <optgroup key={p.id} label={p.displayName || p.id}>
                    {p.models.map((m) => (
                      <option key={`${p.id}::${m.id}`} value={`${p.id}::${m.id}`}>
                        {m.displayName || m.id}
                      </option>
                    ))}
                  </optgroup>
                ))}
            </select>

            {activeModel &&
              activeModel.reasoningEnabled &&
              activeModel.reasoningLevels.length > 0 && (
                <select
                  aria-label={t("companion.modelSwitcher.reasoningLabel")}
                  disabled={isBusy || switchingModel || !aiSettings}
                  value={activeReasoningValue}
                  onChange={(e) => void handleReasoningLevelChange(e.target.value)}
                  className="fictil-input max-w-[120px] shrink-0 rounded-lg px-2 py-1 text-[11px] disabled:opacity-60"
                  style={{
                    borderColor: "var(--fictil-border)",
                    backgroundColor: "var(--fictil-bg)",
                  }}
                >
                  {activeModel.reasoningLevels.map((opt) => (
                    <option key={opt.level} value={opt.level}>
                      {opt.level.toLowerCase() === "off"
                        ? t("companion.modelSwitcher.reasoningOff")
                        : opt.level}
                    </option>
                  ))}
                </select>
              )}
          </div>

          <div className="flex items-end gap-2">
            <label htmlFor={composerId} className="visually-hidden">
              {t("companion.chat.composerLabel")}
            </label>
            <textarea
              ref={composerRef}
              id={composerId}
              rows={2}
              value={prompt}
              disabled={sending}
              placeholder={t("companion.chat.placeholder")}
              onChange={(e) => setPrompt(e.target.value)}
              onKeyDown={handleComposerKeyDown}
              className="fictil-input min-h-[52px] flex-1 resize-none rounded-xl px-3 py-2 text-xs leading-relaxed"
            />
            {isBusy ? (
              <button
                type="button"
                disabled={cancelling}
                onClick={() => void handleCancelTurn()}
                className="inline-flex min-h-[52px] shrink-0 items-center justify-center gap-1 rounded-xl border px-3 text-xs font-semibold transition disabled:opacity-60"
                style={{
                  borderColor: "var(--fictil-danger)",
                  backgroundColor: "var(--fictil-surface)",
                  color: "var(--fictil-danger)",
                }}
              >
                <StopIcon className="h-3.5 w-3.5" />
                <span>
                  {cancelling
                    ? t("companion.chat.cancelling")
                    : t("companion.chat.cancel")}
                </span>
              </button>
            ) : (
              <button
                type="submit"
                disabled={sending || !prompt.trim() || visionBlocked}
                className="inline-flex min-h-[52px] shrink-0 items-center justify-center gap-1 rounded-xl px-3.5 text-xs font-semibold transition disabled:opacity-50"
                style={{
                  backgroundColor: "var(--fictil-accent)",
                  color: "var(--fictil-accent-ink)",
                }}
              >
                {sending ? (
                  <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
                ) : (
                  <SendIcon className="h-3.5 w-3.5" />
                )}
                <span>
                  {sending ? t("companion.chat.sending") : t("companion.chat.send")}
                </span>
              </button>
            )}
          </div>
        </form>
      </div>

      {/* Timeline View */}
      <div
        id={timelinePanelId}
        role="tabpanel"
        aria-labelledby={timelineTabId}
        hidden={tab !== "timeline"}
        className="min-h-0 flex-1 overflow-y-auto"
      >
        <SnapshotTimeline
          appId={appId}
          active={tab === "timeline"}
          busy={Boolean(isBusy)}
          refreshToken={timelineRefreshToken}
          onSnapshotCountChange={setSnapshotCount}
          onRollbackComplete={() => {
            setAnnotatedBase64(null);
            void syncSession();
          }}
        />
      </div>

      {/* HiDPI Red-Box / Brush Screenshot Annotator Modal */}
      {baseCapture && (
        <ScreenshotAnnotator
          open={annotatorOpen}
          screenshotBase64={baseCapture.png_base64}
          width={baseCapture.width}
          height={baseCapture.height}
          onClose={handleCloseAnnotator}
          onApply={handleApplyAnnotation}
        />
      )}
        </div>
        {standalone && (
          <div
            id="fictil-stage-overlay"
            className="pointer-events-none absolute inset-0 z-40 overflow-hidden"
          />
        )}
      </div>
    </div>
  );
}
