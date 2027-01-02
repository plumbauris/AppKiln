import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useTranslation } from "react-i18next";
import { ApprovalCard } from "../components/ApprovalCard";
import { NetworkAlertToast } from "../components/NetworkAlertToast";
import {
  AlertIcon,
  CloseIcon,
  FictilMark,
  LaunchIcon,
  PinIcon,
  PlayIcon,
  PlusIcon,
  RefreshIcon,
  SparkIcon,
  StopIcon,
} from "../components/Icons";
import {
  basenameFromPath,
  disableWidget,
  enableWidget,
  extractErrorMessage,
  getPillState,
  getPillSummary,
  hasAnyTriggerContext,
  importSource,
  invokeTrigger,
  isDesktopRuntime,
  launchApp,
  matchTriggers,
  openCompanionWindow,
  readClipboardContext,
  respondApproval,
  respondCompanionApproval,
  respondStudioAssistantApproval,
  retryOnboarding,
  setPillExpanded,
  setPillHoverReveal,
  showStudioWindow,
  stopApp,
} from "../lib/fictilApi";
import type {
  ApprovalDecision,
  ClipboardContextSnapshot,
  OnboardingJobSnapshot,
  PillAppEntry,
  PillPendingApproval,
  PillStateSnapshot,
  PillSummary,
  TriggerMatch,
} from "../lib/fictilApi";
import { classifyOmniInput } from "../lib/theme";

const EVENT_PILL_STATE = "fictil://pill-state";
const SAFE_ICON_DATA_URL_RE =
  /^data:image\/(?:png|jpeg|jpg|webp|gif|x-icon|vnd\.microsoft\.icon);base64,/i;

const DEFAULT_PILL_STATE: PillStateSnapshot = {
  visible: true,
  expanded: false,
  auto_hide: false,
  edge_collapsed: false,
  fullscreen_hidden: false,
  hotkey: "Alt+Shift+K",
  hotkey_registered: true,
  backdrop_support: "win11_backdrop",
};

function safeIconSrc(iconDataUrl: string | null): string | null {
  if (!iconDataUrl) return null;
  const trimmed = iconDataUrl.trim();
  return SAFE_ICON_DATA_URL_RE.test(trimmed) ? trimmed : null;
}

function appMonogram(name: string): string {
  const trimmed = name.trim();
  if (!trimmed) return "K";
  const first = Array.from(trimmed)[0] ?? "K";
  return first.toUpperCase();
}

const DOCK_MAX_VISIBLE_APPS = 10;
const DOCK_WAVE_RADIUS = 2.15;

function computeDockWave(
  pointerSlot: number | null,
  slotIndex: number,
  reducedMotion: boolean,
): { scale: number; translateY: number; marginX: number } {
  if (pointerSlot === null || reducedMotion) {
    return { scale: 1, translateY: 0, marginX: 0 };
  }
  const dist = Math.abs(pointerSlot - slotIndex);
  if (dist >= DOCK_WAVE_RADIUS) {
    return { scale: 1, translateY: 0, marginX: 0 };
  }
  const influence = Math.pow(Math.cos((dist / DOCK_WAVE_RADIUS) * (Math.PI / 2)), 2);
  return {
    scale: 1 + 0.24 * influence,
    translateY: 2.5 * influence,
    marginX: Math.round(influence * 5),
  };
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

export function PillView() {
  const { t } = useTranslation();
  const inDesktop = isDesktopRuntime();
  const omniInputId = useId();
  const omniErrId = useId();

  const [pillState, setPillState] = useState<PillStateSnapshot>(DEFAULT_PILL_STATE);
  const [summary, setSummary] = useState<PillSummary | null>(null);
  const [omniValue, setOmniValue] = useState("");
  const [omniError, setOmniError] = useState<string | null>(null);
  const [importNotice, setImportNotice] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);
  const [busyAppId, setBusyAppId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [triggerCtx, setTriggerCtx] = useState<ClipboardContextSnapshot | null>(
    null,
  );
  const [triggerMatches, setTriggerMatches] = useState<TriggerMatch[]>([]);
  const [triggerLoading, setTriggerLoading] = useState(false);
  const [triggerNotice, setTriggerNotice] = useState<string | null>(null);
  const [dragHovering, setDragHovering] = useState(false);
  const [dockPointerSlot, setDockPointerSlot] = useState<number | null>(null);
  const [hoveredDockMeta, setHoveredDockMeta] = useState<{
    label: string;
    running?: boolean;
  } | null>(null);

  const mountedRef = useRef(true);
  const omniRef = useRef<HTMLInputElement | null>(null);
  const approvalsRef = useRef<HTMLElement | null>(null);
  const dockRowRef = useRef<HTMLDivElement | null>(null);
  const dockLeaveTimerRef = useRef<number | null>(null);
  const wasExpandedRef = useRef(false);
  const pendingScrollToApprovalsRef = useRef(false);

  // Mark document & body as transparent `/pill` overlay window while mounted.
  useEffect(() => {
    const html = document.documentElement;
    const body = document.body;
    html.classList.add("fictil-pill-window");
    body.classList.add("fictil-pill-window");
    return () => {
      html.classList.remove("fictil-pill-window");
      body.classList.remove("fictil-pill-window");
    };
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (dockLeaveTimerRef.current !== null) {
        window.clearTimeout(dockLeaveTimerRef.current);
        dockLeaveTimerRef.current = null;
      }
    };
  }, []);

  const refreshSummary = useCallback(
    async (allowSpawn = true) => {
      if (!inDesktop) return;
      try {
        const next = await getPillSummary({ allowSpawn });
        if (mountedRef.current) {
          setSummary(next);
        }
      } catch {
        // Transient startup error; retried on next expand or poll tick.
      }
    },
    [inDesktop],
  );

  useEffect(() => {
    if (!inDesktop) return;
    let active = true;
    let unlisten: (() => void) | null = null;

    void getPillState()
      .then((next) => {
        if (active) setPillState(next);
      })
      .catch(() => {});

    void refreshSummary();

    void listen<PillStateSnapshot>(EVENT_PILL_STATE, (event) => {
      if (!active || !event.payload) return;
      setPillState(event.payload);
      if (event.payload.expanded) {
        void refreshSummary();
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
  }, [inDesktop, refreshSummary]);

  // Refresh live counts in the background without respawning a stopped fictild.exe.
  useEffect(() => {
    if (!inDesktop) return;
    const intervalMs = pillState.expanded ? 2000 : 5000;
    const timer = window.setInterval(() => {
      void refreshSummary(false);
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [inDesktop, pillState.expanded, refreshSummary]);

  // Focus Omni input or scroll directly to approvals only on false -> true expansion.
  useEffect(() => {
    const wasExpanded = wasExpandedRef.current;
    wasExpandedRef.current = pillState.expanded;

    if (!pillState.expanded) {
      if (wasExpanded) {
        pendingScrollToApprovalsRef.current = false;
      }
      return;
    }

    if (wasExpanded) {
      return;
    }

    const shouldScrollToApprovals = pendingScrollToApprovalsRef.current;
    pendingScrollToApprovalsRef.current = false;

    const raf = window.requestAnimationFrame(() => {
      if (shouldScrollToApprovals && approvalsRef.current) {
        approvalsRef.current.scrollIntoView({ block: "start" });
      } else {
        omniRef.current?.focus({ preventScroll: true });
      }
    });
    return () => window.cancelAnimationFrame(raf);
  }, [pillState.expanded]);

  const runTriggerMatch = useCallback(
    async (ctx: ClipboardContextSnapshot, showEmptyNotice: boolean) => {
      if (!inDesktop) return;
      if (!hasAnyTriggerContext(ctx)) {
        setTriggerCtx(null);
        setTriggerMatches([]);
        if (showEmptyNotice) {
          setTriggerNotice(t("ecosystem.triggers.noMatchNotice"));
        }
        return;
      }
      setTriggerCtx(ctx);
      setTriggerLoading(true);
      setTriggerNotice(null);
      try {
        const matches = await matchTriggers({
          text: ctx.text,
          filePaths: ctx.filePaths,
          hasImage: ctx.hasImage,
        });
        if (!mountedRef.current) return;
        setTriggerMatches(matches);
        if (showEmptyNotice && matches.length === 0) {
          setTriggerNotice(t("ecosystem.triggers.noMatchNotice"));
        }
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setTriggerLoading(false);
        }
      }
    },
    [inDesktop, t],
  );

  const handlePeekClipboard = useCallback(async () => {
    if (!inDesktop) return;
    setActionError(null);
    setTriggerNotice(null);
    setTriggerLoading(true);
    try {
      const snap = await readClipboardContext();
      if (!mountedRef.current) return;
      await runTriggerMatch(snap, true);
    } catch (err) {
      if (mountedRef.current) {
        setActionError(extractErrorMessage(err));
        setTriggerLoading(false);
      }
    }
  }, [inDesktop, runTriggerMatch]);

  const handleInvokeTriggerMatch = useCallback(
    async (match: TriggerMatch) => {
      if (!inDesktop) return;
      setActionError(null);
      setTriggerNotice(null);
      setBusyAppId(match.appId);
      try {
        const filePath =
          match.matchKind === "file_extension"
            ? match.matchedValue
            : (triggerCtx?.filePaths[0] ?? null);
        await invokeTrigger({
          appId: match.appId,
          triggerId: match.triggerId,
          text: triggerCtx?.text ?? (omniValue.trim() || null),
          filePath,
          hasImage: triggerCtx?.hasImage ?? false,
          openWindow: true,
          launch: true,
        });
        if (!mountedRef.current) return;
        setTriggerNotice(
          t("ecosystem.triggers.invokedSuccess", { app: match.appName }),
        );
        await refreshSummary();
      } catch (err) {
        if (mountedRef.current) {
          setActionError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setBusyAppId(null);
        }
      }
    },
    [inDesktop, omniValue, refreshSummary, t, triggerCtx],
  );

  // Listen to native OS drag-drop onto the Pill window (auto-expands & matches file triggers).
  useEffect(() => {
    if (!inDesktop) return;
    let active = true;
    const unlisteners: (() => void)[] = [];

    const extractPaths = (payload: unknown): string[] => {
      if (Array.isArray(payload)) {
        return payload.filter((v): v is string => typeof v === "string");
      }
      if (
        payload &&
        typeof payload === "object" &&
        "paths" in payload &&
        Array.isArray((payload as { paths?: unknown }).paths)
      ) {
        return ((payload as { paths: unknown[] }).paths).filter(
          (v): v is string => typeof v === "string",
        );
      }
      return [];
    };

    void Promise.all([
      listen("tauri://drag-enter", () => {
        if (active) setDragHovering(true);
      }),
      listen("tauri://drag-leave", () => {
        if (active) setDragHovering(false);
      }),
      listen("tauri://drag-drop", (event) => {
        if (!active) return;
        setDragHovering(false);
        const paths = extractPaths(event.payload);
        if (paths.length === 0) return;
        void (async () => {
          try {
            const next = await setPillExpanded(true);
            if (active) setPillState(next);
          } catch {
            // Non-fatal: continue matching even if already expanded.
          }
          if (active) {
            await runTriggerMatch(
              { text: null, filePaths: paths, hasImage: false },
              true,
            );
          }
        })();
      }),
    ])
      .then((fns) => {
        if (!active) {
          fns.forEach((fn) => fn());
        } else {
          unlisteners.push(...fns);
        }
      })
      .catch(() => {});

    return () => {
      active = false;
      unlisteners.forEach((fn) => fn());
    };
  }, [inDesktop, runTriggerMatch]);

  const handleCollapse = useCallback(async () => {
    pendingScrollToApprovalsRef.current = false;
    setOmniError(null);
    setActionError(null);
    if (!inDesktop) {
      setPillState((prev) => ({ ...prev, expanded: false }));
      return;
    }
    try {
      const next = await setPillExpanded(false);
      if (mountedRef.current) setPillState(next);
    } catch (err) {
      if (mountedRef.current) setActionError(extractErrorMessage(err));
    }
  }, [inDesktop]);

  // Escape collapses the expanded island back to the capsule (ignoring active IME composition).
  useEffect(() => {
    if (!pillState.expanded) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.isComposing && event.keyCode !== 229) {
        event.preventDefault();
        void handleCollapse();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [pillState.expanded, handleCollapse]);

  const handleExpand = useCallback(
    async (scrollToApprovals = false) => {
      pendingScrollToApprovalsRef.current = scrollToApprovals;
      setActionError(null);
      if (!inDesktop) {
        setPillState((prev) => ({ ...prev, expanded: true, edge_collapsed: false }));
        return;
      }
      try {
        const next = await setPillExpanded(true);
        if (mountedRef.current) {
          setPillState(next);
        }
        void refreshSummary();
      } catch (err) {
        pendingScrollToApprovalsRef.current = false;
        if (mountedRef.current) setActionError(extractErrorMessage(err));
      }
    },
    [inDesktop, refreshSummary],
  );

  const handleHoverReveal = useCallback(
    async (revealed: boolean) => {
      if (!inDesktop) return;
      try {
        const next = await setPillHoverReveal(revealed);
        if (mountedRef.current) setPillState(next);
      } catch {
        // Non-fatal hover transition failure.
      }
    },
    [inDesktop],
  );

  const omniClassification = useMemo(
    () => classifyOmniInput(omniValue),
    [omniValue],
  );

  // Debounced regex/text trigger matching as user types in the expanded Omni search bar.
  useEffect(() => {
    if (!inDesktop || !pillState.expanded) return;
    if (omniClassification.kind !== "search") return;
    const trimmed = omniValue.trim();
    if (trimmed.length < 3) return;
    const timer = window.setTimeout(() => {
      void runTriggerMatch(
        { text: trimmed, filePaths: [], hasImage: false },
        false,
      );
    }, 220);
    return () => window.clearTimeout(timer);
  }, [inDesktop, omniClassification.kind, omniValue, pillState.expanded, runTriggerMatch]);

  const activeJobAppIds = useMemo(
    () => new Set((summary?.active_jobs ?? []).map((job) => job.app_id)),
    [summary?.active_jobs],
  );

  const filteredApps = useMemo(() => {
    const apps = summary?.apps ?? [];
    const matched =
      omniClassification.kind === "search"
        ? apps.filter((app) => {
            const needle = omniClassification.value.toLowerCase();
            return (
              app.name.toLowerCase().includes(needle) ||
              app.id.toLowerCase().includes(needle)
            );
          })
        : apps;

    const rank = (app: PillAppEntry): number => {
      if (app.state === "uninstalling") return 4;
      if (app.state === "importing") {
        return activeJobAppIds.has(app.id) ? 2 : 3;
      }
      return app.running ? 0 : 1;
    };

    return [...matched].sort((a, b) => {
      const diff = rank(a) - rank(b);
      if (diff !== 0) return diff;
      return a.name.localeCompare(b.name);
    });
  }, [summary?.apps, omniClassification, activeJobAppIds]);

  const readyCount = useMemo(
    () =>
      (summary?.apps ?? []).filter(
        (app) => app.state !== "importing" && app.state !== "uninstalling",
      ).length,
    [summary?.apps],
  );

  const dockReadyApps = useMemo(() => {
    const ready = (summary?.apps ?? []).filter(
      (app) => app.state === "draft" || app.state === "installed",
    );
    return [...ready].sort((a, b) => {
      if (a.running !== b.running) return a.running ? -1 : 1;
      return a.name.localeCompare(b.name);
    });
  }, [summary?.apps]);

  const dockVisibleApps = useMemo(
    () => dockReadyApps.slice(0, DOCK_MAX_VISIBLE_APPS),
    [dockReadyApps],
  );
  const dockOverflowCount = Math.max(0, dockReadyApps.length - dockVisibleApps.length);

  const incompleteCount = useMemo(
    () =>
      (summary?.apps ?? []).filter(
        (app) => app.state === "importing" && !activeJobAppIds.has(app.id),
      ).length,
    [summary?.apps, activeJobAppIds],
  );

  async function handleOmniSubmit(event: FormEvent) {
    event.preventDefault();
    setOmniError(null);
    setImportNotice(null);
    setActionError(null);

    const classified = classifyOmniInput(omniValue);
    if (classified.kind === "empty" || classified.kind === "search") {
      return;
    }

    if (classified.error) {
      setOmniError(t(`import.errors.${classified.error}`));
      return;
    }

    if (!inDesktop) return;
    setImporting(true);
    try {
      const result =
        classified.kind === "git_url"
          ? await importSource({ sourceType: "git", url: classified.value })
          : await importSource({ sourceType: "local_dir", path: classified.value });
      if (!mountedRef.current) return;
      setOmniValue("");
      setImportNotice(result.app_id);
      await refreshSummary();
    } catch (err) {
      if (mountedRef.current) {
        setOmniError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setImporting(false);
      }
    }
  }

  async function handleLaunchOrFocus(app: PillAppEntry) {
    if (
      !inDesktop ||
      app.state === "importing" ||
      app.state === "uninstalling"
    ) {
      return;
    }
    setActionError(null);
    setBusyAppId(app.id);
    try {
      await launchApp(app.id, true);
      await refreshSummary();
    } catch (err) {
      if (mountedRef.current) setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setBusyAppId(null);
    }
  }

  async function handleStop(app: PillAppEntry) {
    if (!inDesktop) return;
    setActionError(null);
    setBusyAppId(app.id);
    try {
      await stopApp(app.id);
      await refreshSummary();
    } catch (err) {
      if (mountedRef.current) setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setBusyAppId(null);
    }
  }

  async function handleToggleWidget(app: PillAppEntry) {
    if (!inDesktop || app.kind !== "web") return;
    setActionError(null);
    setBusyAppId(app.id);
    try {
      if (app.widget_active) {
        await disableWidget(app.id);
      } else {
        await enableWidget(app.id);
      }
      await refreshSummary();
    } catch (err) {
      if (mountedRef.current) setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setBusyAppId(null);
    }
  }

  async function handleCustomize(app: PillAppEntry) {
    if (!inDesktop) return;
    setActionError(null);
    setBusyAppId(app.id);
    try {
      await openCompanionWindow(app.id);
    } catch (err) {
      if (mountedRef.current) setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setBusyAppId(null);
    }
  }

  async function handleRetry(app: PillAppEntry) {
    if (!inDesktop) return;
    setActionError(null);
    setBusyAppId(app.id);
    try {
      await retryOnboarding(app.id);
      if (!mountedRef.current) return;
      setImportNotice(app.id);
      await refreshSummary();
    } catch (err) {
      if (mountedRef.current) setActionError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current) setBusyAppId(null);
    }
  }

  async function handleSubmitApproval(
    item: PillPendingApproval,
    decision: ApprovalDecision,
  ) {
    if (item.source === "onboarding") {
      if (!item.job_id) {
        throw new Error("Missing onboarding job_id for approval.");
      }
      await respondApproval(item.job_id, item.approval.id, decision);
    } else if (item.source === "studio_assistant") {
      await respondStudioAssistantApproval(item.approval.id, decision);
    } else if (item.source === "companion") {
      await respondCompanionApproval(item.app_id, item.approval.id, decision);
    } else {
      const exhaustive: never = item.source;
      throw new Error(`Unsupported approval source: ${String(exhaustive)}`);
    }
  }

  function phaseLabel(job: OnboardingJobSnapshot): string {
    if (job.phase.phase === "self_healing") {
      return t("onboarding.phases.self_healing", {
        round: job.phase.round,
        maxRounds: job.phase.max_rounds,
      });
    }
    return t(`onboarding.phases.${job.phase.phase}`);
  }

  const runningCount = summary?.running_count ?? 0;
  const pendingApprovals = summary?.pending_approvals ?? [];
  const pendingCount = summary?.pending_approval_count ?? pendingApprovals.length;
  const activeJobs = summary?.active_jobs ?? [];

  // State 1: Auto-hidden top-edge glow strip (120 x 6 px)
  if (pillState.edge_collapsed && !pillState.expanded) {
    return (
      <div className="flex h-full w-full items-start justify-center bg-transparent">
        <button
          type="button"
          aria-label={t("pill.edgeRevealAria")}
          onMouseEnter={() => void handleHoverReveal(true)}
          onFocus={() => void handleHoverReveal(true)}
          onClick={() => void handleHoverReveal(true)}
          className="fictil-pill-edge-bar h-full w-full cursor-pointer border-0 p-0 opacity-80"
        />
      </div>
    );
  }

  // State 2: Seelen-UI / macOS style floating glass icon dock
  if (!pillState.expanded) {
    const reducedMotion = prefersReducedMotion();
    const totalDockSlots = 2 + dockVisibleApps.length; // [brand, ...apps, expand/more]
    const cancelPendingLeave = () => {
      if (dockLeaveTimerRef.current !== null) {
        window.clearTimeout(dockLeaveTimerRef.current);
        dockLeaveTimerRef.current = null;
      }
    };
    const scheduleDockLeave = () => {
      setDockPointerSlot(null);
      setHoveredDockMeta(null);
      if (pillState.auto_hide && !pillState.expanded) {
        cancelPendingLeave();
        dockLeaveTimerRef.current = window.setTimeout(() => {
          dockLeaveTimerRef.current = null;
          void handleHoverReveal(false);
        }, 160);
      }
    };
    const handleDockPointerMove = (clientX: number) => {
      cancelPendingLeave();
      if (reducedMotion) return;
      if (dockVisibleApps.length === 0) {
        setDockPointerSlot(0);
        return;
      }
      const row = dockRowRef.current;
      if (!row) return;
      const rect = row.getBoundingClientRect();
      if (rect.width <= 0) return;
      const ratio = (clientX - rect.left) / rect.width;
      const clamped = Math.max(-0.5, Math.min(totalDockSlots - 0.5, ratio * totalDockSlots - 0.5));
      setDockPointerSlot(clamped);
    };

    const brandWave = computeDockWave(dockPointerSlot, 0, reducedMotion);
    const expandSlotIdx = 1 + dockVisibleApps.length;
    const expandWave = computeDockWave(dockPointerSlot, expandSlotIdx, reducedMotion);

    return (
      <div
        className="flex h-full w-full flex-col items-center justify-start bg-transparent pt-1.5"
        onMouseEnter={cancelPendingLeave}
        onMouseLeave={scheduleDockLeave}
      >
        <div
          className="fictil-dock-bar fictil-dock-enter flex items-center rounded-[20px] px-3 py-1.5"
          style={{ color: "var(--fictil-ink)" }}
          onMouseMove={(e) => handleDockPointerMove(e.clientX)}
          onMouseLeave={() => {
            setDockPointerSlot(null);
            setHoveredDockMeta(null);
          }}
        >
          <div ref={dockRowRef} className="flex items-center gap-1.5">
            {/* Slot 0: Fictil Brand -> Open Studio Home */}
            <div
              className="flex flex-col items-center"
              style={{
                marginInline: `${brandWave.marginX}px`,
                transition: "margin 130ms cubic-bezier(0.22, 1, 0.36, 1)",
              }}
            >
              <button
                type="button"
                aria-label={t("pill.dock.openHomeAria")}
                onClick={() => {
                  void showStudioWindow(null);
                  if (pillState.auto_hide) {
                    void handleHoverReveal(false);
                  }
                }}
                onMouseEnter={() =>
                  setHoveredDockMeta({
                    label: t("pill.dock.openHomeTooltip", { hotkey: pillState.hotkey }),
                  })
                }
                onFocus={() =>
                  setHoveredDockMeta({
                    label: t("pill.dock.openHomeTooltip", { hotkey: pillState.hotkey }),
                  })
                }
                onBlur={() => setHoveredDockMeta(null)}
                className="fictil-dock-tile relative flex h-9 w-9 cursor-pointer items-center justify-center rounded-[11px]"
                style={{
                  transform: `translateY(${brandWave.translateY}px) scale(${brandWave.scale})`,
                  transformOrigin: "center top",
                }}
              >
                <FictilMark className="h-6 w-6" />
                {pendingCount > 0 && (
                  <span
                    aria-label={t("pill.pendingApprovalsAria", { count: pendingCount })}
                    className="fictil-approval-pulse font-mono-tech absolute -end-1 -top-1 flex h-4 min-w-4 items-center justify-center rounded-full px-1 text-[9px] font-bold leading-none shadow-sm"
                    style={{
                      backgroundColor: "var(--fictil-amber)",
                      color: "#ffffff",
                    }}
                  >
                    {pendingCount}
                  </span>
                )}
              </button>
              <span
                aria-hidden="true"
                className="mt-1 h-[3px] w-1 rounded-full"
                style={{
                  backgroundColor:
                    runningCount > 0 ? "var(--fictil-sage)" : "transparent",
                }}
              />
            </div>

            {dockVisibleApps.length > 0 && (
              <span
                aria-hidden="true"
                className="mx-0.5 h-6 w-px shrink-0 rounded-full"
                style={{
                  backgroundColor:
                    "color-mix(in oklab, var(--fictil-ink) 16%, transparent)",
                }}
              />
            )}

            {/* Slots 1..N: App Icon Tiles */}
            {dockVisibleApps.map((app, index) => {
              const slotIdx = 1 + index;
              const wave = computeDockWave(dockPointerSlot, slotIdx, reducedMotion);
              const iconSrc = safeIconSrc(app.icon_data_url);
              const busy = busyAppId === app.id;
              return (
                <div
                  key={app.id}
                  className="flex flex-col items-center"
                  style={{
                    marginInline: `${wave.marginX}px`,
                    transition: "margin 130ms cubic-bezier(0.22, 1, 0.36, 1)",
                  }}
                >
                  <button
                    type="button"
                    disabled={busy}
                    aria-label={
                      app.running
                        ? t("pill.dock.focusAppAria", { name: app.name })
                        : t("pill.dock.launchAppAria", { name: app.name })
                    }
                    onClick={() => void handleLaunchOrFocus(app)}
                    onMouseEnter={() =>
                      setHoveredDockMeta({ label: app.name, running: app.running })
                    }
                    onFocus={() =>
                      setHoveredDockMeta({ label: app.name, running: app.running })
                    }
                    onBlur={() => setHoveredDockMeta(null)}
                    className="fictil-dock-tile relative flex h-9 w-9 cursor-pointer items-center justify-center overflow-hidden rounded-[11px] disabled:opacity-70"
                    style={{
                      transform: `translateY(${wave.translateY}px) scale(${wave.scale})`,
                      transformOrigin: "center top",
                    }}
                  >
                    {iconSrc ? (
                      <img
                        src={iconSrc}
                        alt=""
                        draggable={false}
                        className="h-6 w-6 object-contain"
                      />
                    ) : (
                      <span
                        className="text-xs font-bold"
                        style={{ color: "var(--fictil-accent)" }}
                      >
                        {appMonogram(app.name)}
                      </span>
                    )}
                    {busy && (
                      <span
                        aria-hidden="true"
                        className="absolute inset-0 flex items-center justify-center rounded-[11px]"
                        style={{
                          backgroundColor:
                            "color-mix(in oklab, var(--fictil-surface) 72%, transparent)",
                        }}
                      >
                        <RefreshIcon
                          className="h-4 w-4 motion-safe:animate-spin"
                          style={{ color: "var(--fictil-accent)" }}
                        />
                      </span>
                    )}
                  </button>
                  <span
                    aria-hidden="true"
                    className="mt-1 rounded-full transition-all duration-150"
                    style={
                      app.running
                        ? {
                            width: "14px",
                            height: "3px",
                            backgroundColor: "var(--fictil-accent)",
                            boxShadow:
                              "0 0 6px color-mix(in oklab, var(--fictil-accent) 65%, transparent)",
                          }
                        : {
                            width: "4px",
                            height: "3px",
                            backgroundColor:
                              "color-mix(in oklab, var(--fictil-ink) 34%, transparent)",
                          }
                    }
                  />
                </div>
              );
            })}

            {/* Right Slot: Empty brand hint OR Expand/Search Launcher tile */}
            {dockVisibleApps.length === 0 ? (
              <button
                type="button"
                aria-label={t("pill.expandAria")}
                onClick={() => void handleExpand(false)}
                className="flex cursor-pointer items-center gap-2 rounded-full border-0 bg-transparent px-2 py-1 text-start"
              >
                <span className="text-xs font-bold tracking-tight">
                  {t("pill.brandLabel")}
                </span>
                <kbd
                  aria-hidden="true"
                  className="font-mono-tech rounded-full border px-1.5 py-0.5 text-[10px] font-medium leading-none"
                  style={{
                    borderColor:
                      "color-mix(in oklab, var(--fictil-border-tint) 45%, transparent)",
                    backgroundColor:
                      "color-mix(in oklab, var(--fictil-surface) 55%, transparent)",
                    color: "var(--fictil-ink-muted)",
                  }}
                >
                  {pillState.hotkey}
                </kbd>
              </button>
            ) : (
              <>
                <span
                  aria-hidden="true"
                  className="mx-0.5 h-6 w-px shrink-0 rounded-full"
                  style={{
                    backgroundColor:
                      "color-mix(in oklab, var(--fictil-ink) 16%, transparent)",
                  }}
                />
                <div
                  className="flex flex-col items-center"
                  style={{
                    marginInline: `${expandWave.marginX}px`,
                    transition: "margin 130ms cubic-bezier(0.22, 1, 0.36, 1)",
                  }}
                >
                  <button
                    type="button"
                    aria-label={t("pill.dock.moreAppsAria")}
                    onClick={() => void handleExpand(false)}
                    onMouseEnter={() =>
                      setHoveredDockMeta({
                        label:
                          dockOverflowCount > 0
                            ? t("pill.dock.overflowTooltip", { count: dockOverflowCount })
                            : t("pill.dock.launcherTooltip"),
                      })
                    }
                    onFocus={() =>
                      setHoveredDockMeta({
                        label:
                          dockOverflowCount > 0
                            ? t("pill.dock.overflowTooltip", { count: dockOverflowCount })
                            : t("pill.dock.launcherTooltip"),
                      })
                    }
                    onBlur={() => setHoveredDockMeta(null)}
                    className="fictil-dock-tile flex h-9 w-9 cursor-pointer items-center justify-center rounded-[11px]"
                    style={{
                      transform: `translateY(${expandWave.translateY}px) scale(${expandWave.scale})`,
                      transformOrigin: "center top",
                      color: "var(--fictil-accent)",
                    }}
                  >
                    {dockOverflowCount > 0 ? (
                      <span className="font-mono-tech text-[11px] font-bold">
                        +{dockOverflowCount}
                      </span>
                    ) : (
                      <PlusIcon className="h-4 w-4" />
                    )}
                  </button>
                  <span
                    aria-hidden="true"
                    className="mt-1 h-[3px] w-1 rounded-full"
                    style={{ backgroundColor: "transparent" }}
                  />
                </div>
              </>
            )}
          </div>
        </div>

        {/* Floating Tooltip beneath hovered dock icon */}
        {hoveredDockMeta && (
          <div
            role="status"
            className="fictil-dock-tooltip pointer-events-none mt-2 inline-flex max-w-[240px] items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
          >
            {hoveredDockMeta.running && (
              <span
                aria-hidden="true"
                className="h-1.5 w-1.5 shrink-0 rounded-full"
                style={{ backgroundColor: "var(--fictil-sage)" }}
              />
            )}
            <span className="truncate">{hoveredDockMeta.label}</span>
          </div>
        )}
      </div>
    );
  }

  // State 3: Expanded floating glass island (580 x 460 px)
  const isImportMode =
    omniClassification.kind === "git_url" ||
    omniClassification.kind === "local_path";

  return (
    <div className="flex h-full w-full items-stretch justify-center bg-transparent">
      <section
        role="dialog"
        aria-label={t("pill.brandLabel")}
        className="fictil-glass fictil-pill-enter flex h-full w-full flex-col overflow-hidden rounded-2xl"
        style={{ color: "var(--fictil-ink)" }}
      >
        {/* Top Omni Input Header */}
        <header
          className="shrink-0 border-b px-3.5 py-2.5"
          style={{
            borderColor:
              "color-mix(in oklab, var(--fictil-border-tint) 26%, transparent)",
          }}
        >
          <form onSubmit={handleOmniSubmit} noValidate className="flex items-center gap-2">
            <FictilMark className="h-6 w-6 shrink-0" />
            <label htmlFor={omniInputId} className="visually-hidden">
              {t("pill.omni.label")}
            </label>
            <div
              data-invalid={omniError ? "true" : "false"}
              className="fictil-glass-search flex min-w-0 flex-1 items-center gap-1.5 rounded-xl px-2.5 py-1"
            >
              <input
                ref={omniRef}
                id={omniInputId}
                type="text"
                value={omniValue}
                spellCheck={false}
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                placeholder={t("pill.omni.placeholder")}
                aria-invalid={omniError ? "true" : "false"}
                aria-describedby={omniError ? omniErrId : undefined}
                onChange={(e) => {
                  setOmniValue(e.target.value);
                  if (omniError) setOmniError(null);
                }}
                className="min-w-0 flex-1 border-0 bg-transparent py-0.5 text-xs outline-none"
                style={{ color: "var(--fictil-ink)" }}
              />
              {omniValue && (
                <button
                  type="button"
                  aria-label={t("pill.omni.clear")}
                  onClick={() => {
                    setOmniValue("");
                    setOmniError(null);
                    omniRef.current?.focus();
                  }}
                  className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-md transition hover:bg-black/5 dark:hover:bg-white/10"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  <CloseIcon className="h-3 w-3" />
                </button>
              )}
              {isImportMode && (
                <button
                  type="submit"
                  disabled={importing}
                  className="inline-flex h-6 shrink-0 items-center gap-1 rounded-lg px-2.5 text-[11px] font-semibold disabled:opacity-60"
                  style={{
                    backgroundColor: "var(--fictil-accent)",
                    color: "var(--fictil-accent-ink)",
                  }}
                >
                  {importing ? (
                    <RefreshIcon className="h-3 w-3 motion-safe:animate-spin" />
                  ) : (
                    <PlusIcon className="h-3 w-3" />
                  )}
                  <span>
                    {importing ? t("pill.omni.importing") : t("pill.omni.importAction")}
                  </span>
                </button>
              )}
            </div>
            <button
              type="button"
              disabled={triggerLoading}
              aria-label={t("ecosystem.triggers.peekClipboard")}
              title={t("ecosystem.triggers.peekClipboard")}
              onClick={() => void handlePeekClipboard()}
              className="fictil-glass-btn inline-flex h-8 shrink-0 items-center gap-1 rounded-xl px-2 text-[11px] font-semibold disabled:opacity-60"
              style={{ color: "var(--fictil-accent)" }}
            >
              {triggerLoading ? (
                <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
              ) : (
                <SparkIcon className="h-3.5 w-3.5" />
              )}
              <span>
                {triggerLoading
                  ? t("ecosystem.triggers.peeking")
                  : t("ecosystem.triggers.peekClipboard")}
              </span>
            </button>
            <button
              type="button"
              aria-label={t("pill.collapseAria")}
              onClick={() => void handleCollapse()}
              className="fictil-glass-btn inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-xl"
              style={{ color: "var(--fictil-ink-muted)" }}
            >
              <CloseIcon className="h-3.5 w-3.5" />
            </button>
          </form>

          {omniError && (
            <p
              id={omniErrId}
              role="alert"
              className="mt-1.5 flex items-start gap-1.5 text-[11px] font-medium"
              style={{ color: "var(--fictil-danger)" }}
            >
              <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span className="min-w-0 break-words">{omniError}</span>
            </p>
          )}

          {importNotice && (
            <div
              role="status"
              className="mt-1.5 flex flex-wrap items-center justify-between gap-2 rounded-xl border px-2.5 py-1.5 text-[11px]"
              style={{
                backgroundColor: "var(--fictil-sage-soft)",
                borderColor: "color-mix(in oklab, var(--fictil-sage) 45%, transparent)",
                color: "var(--fictil-ink)",
              }}
            >
              <span className="font-medium">
                {t("pill.omni.importStarted", { appId: importNotice })}
              </span>
              <button
                type="button"
                onClick={() => void showStudioWindow(null)}
                className="font-semibold underline underline-offset-2"
                style={{ color: "var(--fictil-sage)" }}
              >
                {t("pill.omni.viewImportDetails")}
              </button>
            </div>
          )}

          {actionError && (
            <p
              role="alert"
              className="mt-1.5 flex items-start gap-1.5 text-[11px] font-medium"
              style={{ color: "var(--fictil-danger)" }}
            >
              <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span className="min-w-0 break-words">{actionError}</span>
            </p>
          )}
        </header>

        {/* Scrollable Content */}
        <div className="fictil-pill-scroll flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-3.5 py-3">
          {/* Drag-Drop Hover Callout */}
          {dragHovering && (
            <div
              role="status"
              className="rounded-xl border border-dashed px-3 py-2.5 text-center text-xs"
              style={{
                borderColor: "var(--fictil-accent)",
                backgroundColor: "var(--fictil-accent-soft)",
                color: "var(--fictil-ink)",
              }}
            >
              <p className="font-semibold">{t("ecosystem.triggers.dropActiveTitle")}</p>
              <p
                className="mt-0.5 text-[11px]"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("ecosystem.triggers.dropActiveHint")}
              </p>
            </div>
          )}

          {/* Context-Aware Trigger Quick-Match Bar */}
          {(triggerMatches.length > 0 || triggerNotice) && (
            <section className="space-y-1.5">
              <div className="flex items-center justify-between gap-2 px-0.5">
                <h2
                  className="text-[11px] font-semibold tracking-wide"
                  style={{ color: "var(--fictil-accent)" }}
                >
                  {t("ecosystem.triggers.sectionTitle")}
                  {triggerMatches.length > 0 ? ` (${triggerMatches.length})` : ""}
                </h2>
                <button
                  type="button"
                  onClick={() => {
                    setTriggerCtx(null);
                    setTriggerMatches([]);
                    setTriggerNotice(null);
                  }}
                  className="text-[11px] font-medium hover:underline"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("ecosystem.triggers.clearContext")}
                </button>
              </div>

              {triggerMatches.length > 0 && (
                <div className="space-y-1.5">
                  <p
                    className="px-0.5 text-[10.5px]"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {triggerCtx && triggerCtx.filePaths.length > 0
                      ? t("ecosystem.triggers.fileSingleAclNote")
                      : t("ecosystem.triggers.clipboardNote")}
                  </p>
                  <ul className="space-y-1.5">
                    {triggerMatches.slice(0, 5).map((match) => {
                      const busy = busyAppId === match.appId;
                      return (
                        <li
                          key={`${match.appId}:${match.triggerId}:${match.matchedValue}`}
                          className="fictil-glass-card flex items-center justify-between gap-2 rounded-xl px-3 py-2 text-xs"
                        >
                          <div className="min-w-0 flex-1">
                            <div className="flex items-center gap-1.5">
                              <span className="truncate font-semibold">
                                {match.appName}
                              </span>
                              <span className="fictil-soft-badge shrink-0 rounded-full px-1.5 py-0.5 text-[10px] font-semibold">
                                {t(`ecosystem.triggers.matchKinds.${match.matchKind}`)}
                              </span>
                            </div>
                            <p
                              className="font-mono-tech mt-0.5 truncate text-[10.5px]"
                              style={{ color: "var(--fictil-ink-muted)" }}
                              title={match.matchedValue}
                            >
                              {match.triggerLabel} ·{" "}
                              {match.matchKind === "file_extension"
                                ? basenameFromPath(match.matchedValue)
                                : match.matchedValue}
                            </p>
                          </div>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleInvokeTriggerMatch(match)}
                            className="inline-flex h-7 shrink-0 items-center gap-1 rounded-lg px-2.5 text-[11px] font-semibold disabled:opacity-60"
                            style={{
                              backgroundColor: "var(--fictil-accent)",
                              color: "var(--fictil-accent-ink)",
                            }}
                          >
                            <LaunchIcon className="h-3 w-3 shrink-0" />
                            <span>{t("ecosystem.triggers.openWith")}</span>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </div>
              )}

              {triggerNotice && (
                <p
                  role="status"
                  aria-live="polite"
                  className="rounded-xl border px-2.5 py-1.5 text-[11px]"
                  style={{
                    borderColor:
                      "color-mix(in oklab, var(--fictil-sage) 40%, transparent)",
                    backgroundColor: "var(--fictil-sage-soft)",
                    color: "var(--fictil-ink)",
                  }}
                >
                  {triggerNotice}
                </p>
              )}
            </section>
          )}

          {/* Pending Approvals */}
          {pendingApprovals.length > 0 && (
            <section ref={approvalsRef} className="space-y-2">
              <div className="flex items-center justify-between gap-2">
                <h2 className="text-[11px] font-semibold uppercase tracking-wide" style={{ color: "var(--fictil-amber)" }}>
                  {t("pill.sections.approvals")} ({pendingApprovals.length})
                </h2>
              </div>
              <div className="space-y-2">
                {pendingApprovals.map((item) => (
                  <ApprovalCard
                    key={`${item.source}:${item.app_id}:${item.approval.id}`}
                    request={item.approval}
                    onSubmitDecision={(decision) =>
                      handleSubmitApproval(item, decision)
                    }
                    onResolved={() => {
                      void refreshSummary();
                    }}
                  />
                ))}
              </div>
            </section>
          )}

          {/* Active Onboarding Jobs */}
          {activeJobs.length > 0 && (
            <section className="space-y-1.5">
              <h2
                className="text-[11px] font-semibold uppercase tracking-wide"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("pill.sections.activeJobs")} ({activeJobs.length})
              </h2>
              <ul className="space-y-1.5">
                {activeJobs.map((job) => (
                  <li
                    key={job.job_id}
                    className="fictil-glass-card flex items-center justify-between gap-2 rounded-xl px-3 py-2 text-xs"
                  >
                    <div className="flex min-w-0 items-center gap-2">
                      <RefreshIcon
                        className="h-3.5 w-3.5 shrink-0 motion-safe:animate-spin"
                        style={{ color: "var(--fictil-accent)" }}
                      />
                      <span className="font-mono-tech truncate font-semibold">
                        {job.app_id}
                      </span>
                      <span className="fictil-soft-badge shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold">
                        {phaseLabel(job)}
                      </span>
                    </div>
                    <button
                      type="button"
                      onClick={() => void showStudioWindow(null)}
                      className="shrink-0 text-[11px] font-semibold hover:underline"
                      style={{ color: "var(--fictil-accent)" }}
                    >
                      {t("pill.jobs.openInStudio")}
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          )}

          {/* Unconfigured First-Run Prompt */}
          {summary && !summary.fictil_root ? (
            <div className="fictil-glass-card rounded-2xl p-5 text-center">
              <p className="text-xs font-semibold">
                {t("pill.apps.unconfiguredTitle")}
              </p>
              <p
                className="mt-1 text-[11px]"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("pill.apps.unconfiguredBody")}
              </p>
              <button
                type="button"
                onClick={() => void showStudioWindow(null)}
                className="mt-3 inline-flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-semibold"
                style={{
                  backgroundColor: "var(--fictil-accent)",
                  color: "var(--fictil-accent-ink)",
                }}
              >
                <LaunchIcon className="h-3.5 w-3.5" />
                <span>{t("pill.apps.openWizard")}</span>
              </button>
            </div>
          ) : (
            <section className="flex flex-1 flex-col gap-2">
              <div className="flex flex-wrap items-center justify-between gap-2 px-0.5">
                <h2
                  className="text-[11px] font-semibold tracking-wide"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("pill.sections.apps")} ({filteredApps.length})
                </h2>
                <div className="flex items-center gap-1.5">
                  {runningCount > 0 && (
                    <span
                      className="font-mono-tech rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-sage-soft)",
                        color: "var(--fictil-sage)",
                      }}
                    >
                      {t("pill.runningBadge", { count: runningCount })}
                    </span>
                  )}
                  {readyCount > 0 && (
                    <span className="fictil-soft-badge font-mono-tech rounded-full px-2 py-0.5 text-[10px] font-semibold">
                      {t("pill.readyBadge", { count: readyCount })}
                    </span>
                  )}
                  {incompleteCount > 0 && (
                    <span
                      className="font-mono-tech rounded-full px-2 py-0.5 text-[10px] font-medium"
                      style={{
                        backgroundColor:
                          "color-mix(in oklab, var(--fictil-surface) 60%, transparent)",
                        color: "var(--fictil-ink-muted)",
                      }}
                    >
                      {t("pill.incompleteBadge", { count: incompleteCount })}
                    </span>
                  )}
                </div>
              </div>

              {filteredApps.length === 0 ? (
                <div className="fictil-glass-card rounded-2xl px-4 py-7 text-center">
                  <p className="text-xs font-semibold">{t("pill.apps.emptyTitle")}</p>
                  <p
                    className="mt-1 text-[11px]"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t("pill.apps.emptyBody")}
                  </p>
                </div>
              ) : (
                <div className="grid grid-cols-1 gap-2 min-[420px]:grid-cols-2">
                  {filteredApps.map((app) => {
                    const iconSrc = safeIconSrc(app.icon_data_url);
                    const busy = busyAppId === app.id;
                    const isUninstalling = app.state === "uninstalling";
                    const isActivelyImporting =
                      app.state === "importing" && activeJobAppIds.has(app.id);
                    const isIncomplete =
                      app.state === "importing" && !activeJobAppIds.has(app.id);
                    const isReady =
                      !isUninstalling && !isActivelyImporting && !isIncomplete;

                    return (
                      <article
                        key={app.id}
                        className="fictil-glass-card flex items-center justify-between gap-2.5 rounded-xl px-2.5 py-2.5"
                        style={
                          app.running && isReady
                            ? {
                                borderColor:
                                  "color-mix(in oklab, var(--fictil-sage) 50%, transparent)",
                              }
                            : undefined
                        }
                      >
                        <button
                          type="button"
                          disabled={busy || !isReady}
                          onClick={() => void handleLaunchOrFocus(app)}
                          className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 border-0 bg-transparent p-0 text-start disabled:cursor-default"
                        >
                          <div
                            className="relative flex h-9 w-9 shrink-0 items-center justify-center overflow-hidden rounded-xl"
                            style={{
                              backgroundColor: isReady
                                ? "var(--fictil-accent-soft)"
                                : "color-mix(in oklab, var(--fictil-surface) 75%, transparent)",
                              color: isReady
                                ? "var(--fictil-accent)"
                                : "var(--fictil-ink-muted)",
                            }}
                          >
                            {iconSrc ? (
                              <img
                                src={iconSrc}
                                alt=""
                                className="h-full w-full object-cover"
                              />
                            ) : (
                              <span className="text-sm font-bold">
                                {appMonogram(app.name)}
                              </span>
                            )}
                            {app.running && isReady && (
                              <span
                                aria-hidden="true"
                                className="absolute right-0.5 bottom-0.5 h-2.5 w-2.5 rounded-full border-2"
                                style={{
                                  backgroundColor: "var(--fictil-sage)",
                                  borderColor: "var(--fictil-surface)",
                                }}
                              />
                            )}
                          </div>
                          <div className="min-w-0 flex-1">
                            <p
                              className="truncate text-[12.5px] font-semibold leading-tight"
                              title={app.name}
                              style={{
                                color: isReady
                                  ? "var(--fictil-ink)"
                                  : "var(--fictil-ink-muted)",
                              }}
                            >
                              {app.name}
                            </p>
                            <p
                              className="mt-0.5 flex items-center gap-1 truncate text-[10.5px]"
                              style={{
                                color:
                                  app.widget_active && isReady
                                    ? "var(--fictil-accent)"
                                    : app.running && isReady
                                      ? "var(--fictil-sage)"
                                      : isIncomplete
                                        ? "var(--fictil-amber)"
                                        : "var(--fictil-ink-muted)",
                              }}
                            >
                              <span>
                                {isUninstalling
                                  ? t("apps.state.uninstalling")
                                  : isActivelyImporting
                                    ? t("apps.state.importing")
                                    : isIncomplete
                                      ? t("pill.apps.incomplete")
                                      : app.widget_active
                                        ? app.widget_layer === "top"
                                          ? t("widgets.badge.pinnedTop")
                                          : t("widgets.badge.pinnedDesktop")
                                        : app.running
                                          ? t("pill.apps.running")
                                          : t(`apps.kind.${app.kind}`)}
                              </span>
                            </p>
                          </div>
                        </button>

                        {/* Compact Right Action */}
                        <div className="flex shrink-0 items-center gap-1">
                          {isUninstalling ? (
                            <span
                              className="inline-flex h-7 items-center gap-1 rounded-lg px-2 text-[10.5px] font-medium opacity-70"
                              style={{ color: "var(--fictil-ink-muted)" }}
                            >
                              <RefreshIcon className="h-3 w-3 motion-safe:animate-spin" />
                            </span>
                          ) : isActivelyImporting ? (
                            <button
                              type="button"
                              onClick={() => void showStudioWindow(null)}
                              className="fictil-soft-badge inline-flex h-7 items-center gap-1 rounded-lg px-2 text-[10.5px] font-semibold"
                            >
                              <RefreshIcon className="h-3 w-3 shrink-0 motion-safe:animate-spin" />
                              <span>{t("apps.state.importing")}</span>
                            </button>
                          ) : isIncomplete ? (
                            <button
                              type="button"
                              disabled={busy}
                              onClick={() => void handleRetry(app)}
                              className="fictil-glass-btn inline-flex h-7 items-center gap-1 rounded-lg px-2.5 text-[11px] font-semibold disabled:opacity-60"
                            >
                              <RefreshIcon
                                className={`h-3 w-3 shrink-0 ${busy ? "motion-safe:animate-spin" : ""}`}
                              />
                              <span>
                                {busy ? t("pill.apps.retrying") : t("pill.apps.retry")}
                              </span>
                            </button>
                          ) : app.running || app.widget_active ? (
                            <>
                              {app.kind === "web" && (
                                <button
                                  type="button"
                                  disabled={busy}
                                  aria-label={
                                    app.widget_active
                                      ? t("widgets.actions.unpinFromDesktop")
                                      : t("widgets.actions.pinToDesktop")
                                  }
                                  title={
                                    app.widget_active
                                      ? t("widgets.actions.unpinFromDesktop")
                                      : t("widgets.actions.pinToDesktop")
                                  }
                                  onClick={() => void handleToggleWidget(app)}
                                  className="fictil-glass-btn inline-flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-60"
                                  style={
                                    app.widget_active
                                      ? { color: "var(--fictil-accent)" }
                                      : { color: "var(--fictil-ink-muted)" }
                                  }
                                >
                                  <PinIcon
                                    filled={Boolean(app.widget_active)}
                                    className="h-3 w-3"
                                  />
                                </button>
                              )}
                              <button
                                type="button"
                                disabled={busy}
                                onClick={() => void handleCustomize(app)}
                                className="fictil-glass-btn-accent inline-flex h-7 items-center gap-1 rounded-lg px-2 text-[10.5px] font-semibold disabled:opacity-60"
                              >
                                <SparkIcon className="h-3 w-3 shrink-0" />
                                <span>{t("pill.apps.customize")}</span>
                              </button>
                              <button
                                type="button"
                                disabled={busy}
                                aria-label={`${t("pill.apps.stop")} ${app.name}`}
                                onClick={() => void handleStop(app)}
                                className="fictil-glass-btn inline-flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-60"
                                style={{ color: "var(--fictil-danger)" }}
                              >
                                <StopIcon className="h-3 w-3" />
                              </button>
                            </>
                          ) : (
                            <>
                              {app.kind === "web" && (
                                <button
                                  type="button"
                                  disabled={busy}
                                  aria-label={t("widgets.actions.pinToDesktop")}
                                  title={t("widgets.actions.pinToDesktop")}
                                  onClick={() => void handleToggleWidget(app)}
                                  className="fictil-glass-btn inline-flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-60"
                                  style={{ color: "var(--fictil-accent)" }}
                                >
                                  <PinIcon className="h-3 w-3" />
                                </button>
                              )}
                              <button
                                type="button"
                                disabled={busy}
                                onClick={() => void handleLaunchOrFocus(app)}
                                className="fictil-glass-btn-accent inline-flex h-7 items-center gap-1 rounded-lg px-2.5 text-[11px] font-semibold disabled:opacity-60"
                              >
                                <PlayIcon className="h-2.5 w-2.5 shrink-0" />
                                <span>{t("pill.apps.launch")}</span>
                              </button>
                            </>
                          )}
                        </div>
                      </article>
                    );
                  })}
                </div>
              )}

              {/* Subtle Bottom Quick-Tip Bar when space permits */}
              {pendingApprovals.length === 0 &&
                activeJobs.length === 0 &&
                filteredApps.length > 0 &&
                filteredApps.length <= 4 && (
                  <div
                    className="mt-auto flex items-center justify-center gap-1.5 rounded-xl px-3 py-2 text-center text-[11px]"
                    style={{
                      backgroundColor:
                        "color-mix(in oklab, var(--fictil-surface) 38%, transparent)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    <SparkIcon
                      className="h-3.5 w-3.5 shrink-0"
                      style={{ color: "var(--fictil-accent)" }}
                    />
                    <span>
                      {t("pill.tips.quickHint", { hotkey: pillState.hotkey })}
                    </span>
                  </div>
                )}
            </section>
          )}
        </div>

        <NetworkAlertToast compact />

        {/* Bottom Quick Action Bar */}
        <footer
          className="flex shrink-0 items-center justify-between gap-2 border-t px-3.5 py-2"
          style={{
            borderColor:
              "color-mix(in oklab, var(--fictil-border-tint) 26%, transparent)",
            backgroundColor:
              "color-mix(in oklab, var(--fictil-surface) 44%, transparent)",
          }}
        >
          <div className="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              onClick={() => void showStudioWindow("open-recipes")}
              className="fictil-glass-btn-accent inline-flex min-h-7 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold"
            >
              <SparkIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{t("pill.footer.recipes")}</span>
            </button>

            <button
              type="button"
              onClick={() => void showStudioWindow("open-import")}
              className="fictil-glass-btn inline-flex min-h-7 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold"
            >
              <PlusIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{t("pill.footer.import")}</span>
            </button>

            <button
              type="button"
              onClick={() => void showStudioWindow(null)}
              className="fictil-glass-btn inline-flex min-h-7 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold"
            >
              <LaunchIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{t("pill.footer.studio")}</span>
            </button>
          </div>

          <button
            type="button"
            onClick={() => void handleCollapse()}
            className="fictil-glass-btn inline-flex min-h-7 items-center gap-1.5 rounded-lg px-2.5 py-1 text-[11px] font-medium"
            style={{ color: "var(--fictil-ink-muted)" }}
          >
            <span>{t("pill.footer.collapse")}</span>
            <kbd
              aria-hidden="true"
              className="font-mono-tech rounded border px-1 text-[9px] leading-tight"
              style={{
                borderColor:
                  "color-mix(in oklab, var(--fictil-border-tint) 40%, transparent)",
              }}
            >
              {t("pill.footer.escHint")}
            </kbd>
          </button>
        </footer>
      </section>
    </div>
  );
}
