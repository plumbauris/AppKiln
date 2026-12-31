import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useTranslation } from "react-i18next";
import { ApprovalCard } from "../components/ApprovalCard";
import {
  AlertIcon,
  CloseIcon,
  KilnMark,
  LaunchIcon,
  PlayIcon,
  PlusIcon,
  RefreshIcon,
  SparkIcon,
  StopIcon,
} from "../components/Icons";
import {
  extractErrorMessage,
  getPillState,
  getPillSummary,
  importSource,
  isDesktopRuntime,
  launchApp,
  openCompanionWindow,
  respondApproval,
  respondCompanionApproval,
  retryOnboarding,
  setPillExpanded,
  setPillHoverReveal,
  showStudioWindow,
  stopApp,
} from "../lib/kilnApi";
import type {
  ApprovalDecision,
  OnboardingJobSnapshot,
  PillAppEntry,
  PillPendingApproval,
  PillStateSnapshot,
  PillSummary,
} from "../lib/kilnApi";
import { classifyOmniInput } from "../lib/theme";

const EVENT_PILL_STATE = "kiln://pill-state";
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

  const mountedRef = useRef(true);
  const omniRef = useRef<HTMLInputElement | null>(null);
  const approvalsRef = useRef<HTMLElement | null>(null);
  const wasExpandedRef = useRef(false);
  const pendingScrollToApprovalsRef = useRef(false);

  // Mark document & body as transparent `/pill` overlay window while mounted.
  useEffect(() => {
    const html = document.documentElement;
    const body = document.body;
    html.classList.add("kiln-pill-window");
    body.classList.add("kiln-pill-window");
    return () => {
      html.classList.remove("kiln-pill-window");
      body.classList.remove("kiln-pill-window");
    };
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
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

  // Refresh live counts in the background without respawning a stopped appkilnd.exe.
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
    } else {
      await respondCompanionApproval(item.app_id, item.approval.id, decision);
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
          className="kiln-pill-edge-bar h-full w-full cursor-pointer border-0 p-0 opacity-80"
        />
      </div>
    );
  }

  // State 2: Collapsed floating glass capsule (280 x 44 px)
  if (!pillState.expanded) {
    return (
      <div
        className="flex h-full w-full items-center justify-center bg-transparent"
        onMouseLeave={() => {
          if (pillState.auto_hide && !pillState.expanded) {
            void handleHoverReveal(false);
          }
        }}
      >
        <div
          className="kiln-glass kiln-pill-enter flex h-full w-full items-center gap-1 rounded-full px-2"
          style={{ color: "var(--kiln-ink)" }}
        >
          <button
            type="button"
            aria-label={t("pill.expandAria")}
            onClick={() => void handleExpand(false)}
            className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded-full border-0 bg-transparent px-1 py-1 text-start"
          >
            <span
              aria-hidden="true"
              className={`h-2 w-2 shrink-0 rounded-full ${
                runningCount > 0 ? "kiln-status-breathe" : ""
              }`}
              style={{
                backgroundColor:
                  runningCount > 0 ? "var(--kiln-sage)" : "var(--kiln-accent)",
              }}
            />
            <KilnMark className="h-5 w-5 shrink-0" />
            <span className="truncate text-xs font-bold tracking-tight">
              {t("pill.brandLabel")}
            </span>

            {runningCount > 0 && (
              <span className="kiln-soft-badge font-mono-tech ms-0.5 shrink-0 rounded-full px-1.5 py-0.5 text-[10px] font-semibold leading-none">
                {runningCount}
              </span>
            )}
          </button>

          {pendingCount > 0 && (
            <button
              type="button"
              aria-label={t("pill.pendingApprovalsAria", { count: pendingCount })}
              onClick={() => void handleExpand(true)}
              className="flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-full border px-1.5 text-[10px] font-bold"
              style={{
                backgroundColor: "var(--kiln-amber-soft)",
                borderColor: "var(--kiln-amber)",
                color: "var(--kiln-amber)",
              }}
            >
              <span
                aria-hidden="true"
                className="kiln-approval-pulse h-1.5 w-1.5 rounded-full"
                style={{ backgroundColor: "var(--kiln-amber)" }}
              />
              <span className="font-mono-tech leading-none">{pendingCount}</span>
            </button>
          )}

          <kbd
            aria-hidden="true"
            className="font-mono-tech hidden max-w-[104px] shrink-0 truncate rounded-full border px-1.5 py-0.5 text-[10px] font-medium leading-none min-[230px]:inline-block"
            style={{
              borderColor: "color-mix(in oklab, var(--kiln-border-tint) 45%, transparent)",
              backgroundColor: "color-mix(in oklab, var(--kiln-surface) 55%, transparent)",
              color: "var(--kiln-ink-muted)",
            }}
          >
            {pillState.hotkey}
          </kbd>
        </div>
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
        className="kiln-glass kiln-pill-enter flex h-full w-full flex-col overflow-hidden rounded-2xl"
        style={{ color: "var(--kiln-ink)" }}
      >
        {/* Top Omni Input Header */}
        <header
          className="shrink-0 border-b px-3.5 py-2.5"
          style={{
            borderColor:
              "color-mix(in oklab, var(--kiln-border-tint) 26%, transparent)",
          }}
        >
          <form onSubmit={handleOmniSubmit} noValidate className="flex items-center gap-2">
            <KilnMark className="h-6 w-6 shrink-0" />
            <label htmlFor={omniInputId} className="visually-hidden">
              {t("pill.omni.label")}
            </label>
            <div
              data-invalid={omniError ? "true" : "false"}
              className="kiln-glass-search flex min-w-0 flex-1 items-center gap-1.5 rounded-xl px-2.5 py-1"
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
                style={{ color: "var(--kiln-ink)" }}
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
                  style={{ color: "var(--kiln-ink-muted)" }}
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
                    backgroundColor: "var(--kiln-accent)",
                    color: "var(--kiln-accent-ink)",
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
              aria-label={t("pill.collapseAria")}
              onClick={() => void handleCollapse()}
              className="kiln-glass-btn inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-xl"
              style={{ color: "var(--kiln-ink-muted)" }}
            >
              <CloseIcon className="h-3.5 w-3.5" />
            </button>
          </form>

          {omniError && (
            <p
              id={omniErrId}
              role="alert"
              className="mt-1.5 flex items-start gap-1.5 text-[11px] font-medium"
              style={{ color: "var(--kiln-danger)" }}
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
                backgroundColor: "var(--kiln-sage-soft)",
                borderColor: "color-mix(in oklab, var(--kiln-sage) 45%, transparent)",
                color: "var(--kiln-ink)",
              }}
            >
              <span className="font-medium">
                {t("pill.omni.importStarted", { appId: importNotice })}
              </span>
              <button
                type="button"
                onClick={() => void showStudioWindow(null)}
                className="font-semibold underline underline-offset-2"
                style={{ color: "var(--kiln-sage)" }}
              >
                {t("pill.omni.viewImportDetails")}
              </button>
            </div>
          )}

          {actionError && (
            <p
              role="alert"
              className="mt-1.5 flex items-start gap-1.5 text-[11px] font-medium"
              style={{ color: "var(--kiln-danger)" }}
            >
              <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span className="min-w-0 break-words">{actionError}</span>
            </p>
          )}
        </header>

        {/* Scrollable Content */}
        <div className="kiln-pill-scroll flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-3.5 py-3">
          {/* Pending Approvals */}
          {pendingApprovals.length > 0 && (
            <section ref={approvalsRef} className="space-y-2">
              <div className="flex items-center justify-between gap-2">
                <h2 className="text-[11px] font-semibold uppercase tracking-wide" style={{ color: "var(--kiln-amber)" }}>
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
                style={{ color: "var(--kiln-ink-muted)" }}
              >
                {t("pill.sections.activeJobs")} ({activeJobs.length})
              </h2>
              <ul className="space-y-1.5">
                {activeJobs.map((job) => (
                  <li
                    key={job.job_id}
                    className="kiln-glass-card flex items-center justify-between gap-2 rounded-xl px-3 py-2 text-xs"
                  >
                    <div className="flex min-w-0 items-center gap-2">
                      <RefreshIcon
                        className="h-3.5 w-3.5 shrink-0 motion-safe:animate-spin"
                        style={{ color: "var(--kiln-accent)" }}
                      />
                      <span className="font-mono-tech truncate font-semibold">
                        {job.app_id}
                      </span>
                      <span className="kiln-soft-badge shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold">
                        {phaseLabel(job)}
                      </span>
                    </div>
                    <button
                      type="button"
                      onClick={() => void showStudioWindow(null)}
                      className="shrink-0 text-[11px] font-semibold hover:underline"
                      style={{ color: "var(--kiln-accent)" }}
                    >
                      {t("pill.jobs.openInStudio")}
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          )}

          {/* Unconfigured First-Run Prompt */}
          {summary && !summary.kiln_root ? (
            <div className="kiln-glass-card rounded-2xl p-5 text-center">
              <p className="text-xs font-semibold">
                {t("pill.apps.unconfiguredTitle")}
              </p>
              <p
                className="mt-1 text-[11px]"
                style={{ color: "var(--kiln-ink-muted)" }}
              >
                {t("pill.apps.unconfiguredBody")}
              </p>
              <button
                type="button"
                onClick={() => void showStudioWindow(null)}
                className="mt-3 inline-flex items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-semibold"
                style={{
                  backgroundColor: "var(--kiln-accent)",
                  color: "var(--kiln-accent-ink)",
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
                  style={{ color: "var(--kiln-ink-muted)" }}
                >
                  {t("pill.sections.apps")} ({filteredApps.length})
                </h2>
                <div className="flex items-center gap-1.5">
                  {runningCount > 0 && (
                    <span
                      className="font-mono-tech rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--kiln-sage-soft)",
                        color: "var(--kiln-sage)",
                      }}
                    >
                      {t("pill.runningBadge", { count: runningCount })}
                    </span>
                  )}
                  {readyCount > 0 && (
                    <span className="kiln-soft-badge font-mono-tech rounded-full px-2 py-0.5 text-[10px] font-semibold">
                      {t("pill.readyBadge", { count: readyCount })}
                    </span>
                  )}
                  {incompleteCount > 0 && (
                    <span
                      className="font-mono-tech rounded-full px-2 py-0.5 text-[10px] font-medium"
                      style={{
                        backgroundColor:
                          "color-mix(in oklab, var(--kiln-surface) 60%, transparent)",
                        color: "var(--kiln-ink-muted)",
                      }}
                    >
                      {t("pill.incompleteBadge", { count: incompleteCount })}
                    </span>
                  )}
                </div>
              </div>

              {filteredApps.length === 0 ? (
                <div className="kiln-glass-card rounded-2xl px-4 py-7 text-center">
                  <p className="text-xs font-semibold">{t("pill.apps.emptyTitle")}</p>
                  <p
                    className="mt-1 text-[11px]"
                    style={{ color: "var(--kiln-ink-muted)" }}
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
                        className="kiln-glass-card flex items-center justify-between gap-2.5 rounded-xl px-2.5 py-2.5"
                        style={
                          app.running && isReady
                            ? {
                                borderColor:
                                  "color-mix(in oklab, var(--kiln-sage) 50%, transparent)",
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
                                ? "var(--kiln-accent-soft)"
                                : "color-mix(in oklab, var(--kiln-surface) 75%, transparent)",
                              color: isReady
                                ? "var(--kiln-accent)"
                                : "var(--kiln-ink-muted)",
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
                                  backgroundColor: "var(--kiln-sage)",
                                  borderColor: "var(--kiln-surface)",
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
                                  ? "var(--kiln-ink)"
                                  : "var(--kiln-ink-muted)",
                              }}
                            >
                              {app.name}
                            </p>
                            <p
                              className="mt-0.5 flex items-center gap-1 truncate text-[10.5px]"
                              style={{
                                color:
                                  app.running && isReady
                                    ? "var(--kiln-sage)"
                                    : isIncomplete
                                      ? "var(--kiln-amber)"
                                      : "var(--kiln-ink-muted)",
                              }}
                            >
                              <span>
                                {isUninstalling
                                  ? t("apps.state.uninstalling")
                                  : isActivelyImporting
                                    ? t("apps.state.importing")
                                    : isIncomplete
                                      ? t("pill.apps.incomplete")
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
                              style={{ color: "var(--kiln-ink-muted)" }}
                            >
                              <RefreshIcon className="h-3 w-3 motion-safe:animate-spin" />
                            </span>
                          ) : isActivelyImporting ? (
                            <button
                              type="button"
                              onClick={() => void showStudioWindow(null)}
                              className="kiln-soft-badge inline-flex h-7 items-center gap-1 rounded-lg px-2 text-[10.5px] font-semibold"
                            >
                              <RefreshIcon className="h-3 w-3 shrink-0 motion-safe:animate-spin" />
                              <span>{t("apps.state.importing")}</span>
                            </button>
                          ) : isIncomplete ? (
                            <button
                              type="button"
                              disabled={busy}
                              onClick={() => void handleRetry(app)}
                              className="kiln-glass-btn inline-flex h-7 items-center gap-1 rounded-lg px-2.5 text-[11px] font-semibold disabled:opacity-60"
                            >
                              <RefreshIcon
                                className={`h-3 w-3 shrink-0 ${busy ? "motion-safe:animate-spin" : ""}`}
                              />
                              <span>
                                {busy ? t("pill.apps.retrying") : t("pill.apps.retry")}
                              </span>
                            </button>
                          ) : app.running ? (
                            <>
                              <button
                                type="button"
                                disabled={busy}
                                onClick={() => void handleCustomize(app)}
                                className="kiln-glass-btn-accent inline-flex h-7 items-center gap-1 rounded-lg px-2 text-[10.5px] font-semibold disabled:opacity-60"
                              >
                                <SparkIcon className="h-3 w-3 shrink-0" />
                                <span>{t("pill.apps.customize")}</span>
                              </button>
                              <button
                                type="button"
                                disabled={busy}
                                aria-label={`${t("pill.apps.stop")} ${app.name}`}
                                onClick={() => void handleStop(app)}
                                className="kiln-glass-btn inline-flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-60"
                                style={{ color: "var(--kiln-danger)" }}
                              >
                                <StopIcon className="h-3 w-3" />
                              </button>
                            </>
                          ) : (
                            <button
                              type="button"
                              disabled={busy}
                              onClick={() => void handleLaunchOrFocus(app)}
                              className="kiln-glass-btn-accent inline-flex h-7 items-center gap-1 rounded-lg px-2.5 text-[11px] font-semibold disabled:opacity-60"
                            >
                              <PlayIcon className="h-2.5 w-2.5 shrink-0" />
                              <span>{t("pill.apps.launch")}</span>
                            </button>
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
                        "color-mix(in oklab, var(--kiln-surface) 38%, transparent)",
                      color: "var(--kiln-ink-muted)",
                    }}
                  >
                    <SparkIcon
                      className="h-3.5 w-3.5 shrink-0"
                      style={{ color: "var(--kiln-accent)" }}
                    />
                    <span>
                      {t("pill.tips.quickHint", { hotkey: pillState.hotkey })}
                    </span>
                  </div>
                )}
            </section>
          )}
        </div>

        {/* Bottom Quick Action Bar */}
        <footer
          className="flex shrink-0 items-center justify-between gap-2 border-t px-3.5 py-2"
          style={{
            borderColor:
              "color-mix(in oklab, var(--kiln-border-tint) 26%, transparent)",
            backgroundColor:
              "color-mix(in oklab, var(--kiln-surface) 44%, transparent)",
          }}
        >
          <div className="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              onClick={() => void showStudioWindow("open-recipes")}
              className="kiln-glass-btn-accent inline-flex min-h-7 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold"
            >
              <SparkIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{t("pill.footer.recipes")}</span>
            </button>

            <button
              type="button"
              onClick={() => void showStudioWindow("open-import")}
              className="kiln-glass-btn inline-flex min-h-7 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold"
            >
              <PlusIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{t("pill.footer.import")}</span>
            </button>

            <button
              type="button"
              onClick={() => void showStudioWindow(null)}
              className="kiln-glass-btn inline-flex min-h-7 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-semibold"
            >
              <LaunchIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{t("pill.footer.studio")}</span>
            </button>
          </div>

          <button
            type="button"
            onClick={() => void handleCollapse()}
            className="kiln-glass-btn inline-flex min-h-7 items-center gap-1.5 rounded-lg px-2.5 py-1 text-[11px] font-medium"
            style={{ color: "var(--kiln-ink-muted)" }}
          >
            <span>{t("pill.footer.collapse")}</span>
            <kbd
              aria-hidden="true"
              className="font-mono-tech rounded border px-1 text-[9px] leading-tight"
              style={{
                borderColor:
                  "color-mix(in oklab, var(--kiln-border-tint) 40%, transparent)",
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
