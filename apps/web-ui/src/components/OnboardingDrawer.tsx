import { useCallback, useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApprovalCard } from "./ApprovalCard";
import { PreInstallReviewCard } from "./PreInstallReviewCard";
import { StageOverlay } from "./StageOverlay";
import {
  AlertIcon,
  CheckIcon,
  CloseIcon,
  LaunchIcon,
  RefreshIcon,
  SettingsIcon,
  ShieldKeyIcon,
  SparkIcon,
} from "./Icons";
import {
  cancelOnboarding,
  extractErrorMessage,
  getOnboardingJob,
  isTerminalOnboardingPhase,
  launchApp,
} from "../lib/fictilApi";
import type { OnboardingJobSnapshot, OnboardingPhase } from "../lib/fictilApi";
import { canTroubleshootFromPhase } from "../lib/studioAssistant";

const STEP_SEQUENCE = [
  "scanning",
  "awaiting_install_plan",
  "awaiting_secrets",
  "provisioning_runtimes",
  "configuring_with_ai",
  "installing_deps",
  "launching",
  "ready",
] as const;

function stepIndexForPhase(phase: OnboardingPhase["phase"]): number {
  switch (phase) {
    case "importing":
    case "scanning":
      return 0;
    case "awaiting_install_plan":
      return 1;
    case "awaiting_secrets":
      return 2;
    case "provisioning_runtimes":
      return 3;
    case "configuring_with_ai":
      return 4;
    case "installing_deps":
      return 5;
    case "launching":
    case "self_healing":
      return 6;
    case "ready":
      return 7;
    default:
      return -1;
  }
}

interface OnboardingDrawerProps {
  open: boolean;
  jobId: string | null;
  appId: string | null;
  onClose: () => void;
  onOpenSecrets: (jobId: string, appId: string, pendingSecrets: NonNullable<OnboardingJobSnapshot["pending_secrets"]>) => void;
  onOpenAiSettings?: () => void;
  onJobUpdated?: (snapshot: OnboardingJobSnapshot) => void;
  onCompleted: (snapshot: OnboardingJobSnapshot) => void;
  onRetry?: (appId: string) => void | Promise<void>;
  onTroubleshootWithAi?: (appId: string, phase: OnboardingPhase["phase"]) => void;
}

export function OnboardingDrawer({
  open,
  jobId,
  appId,
  onClose,
  onOpenSecrets,
  onOpenAiSettings,
  onJobUpdated,
  onCompleted,
  onRetry,
  onTroubleshootWithAi,
}: OnboardingDrawerProps) {
  const { t, i18n } = useTranslation();
  const isEn = i18n.language === "en";

  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const logContainerRef = useRef<HTMLDivElement | null>(null);
  const stickToBottomRef = useRef(true);
  const mountedRef = useRef(true);
  const openRef = useRef(open);
  const completedNotifiedRef = useRef<string | null>(null);
  const loadedJobIdRef = useRef<string | null>(null);
  const onJobUpdatedRef = useRef(onJobUpdated);
  const onCompletedRef = useRef(onCompleted);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    openRef.current = open;
  }, [open]);

  useEffect(() => {
    onJobUpdatedRef.current = onJobUpdated;
    onCompletedRef.current = onCompleted;
  }, [onJobUpdated, onCompleted]);

  const [snapshot, setSnapshot] = useState<OnboardingJobSnapshot | null>(null);
  const [lastActiveStepIdx, setLastActiveStepIdx] = useState<number>(-1);
  const [pollError, setPollError] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [openingApp, setOpeningApp] = useState(false);

  const titleId = useId();

  useEffect(() => {
    if (open && jobId && bodyRef.current) {
      bodyRef.current.scrollTop = 0;
    }
  }, [open, jobId]);

  const fetchOnce = useCallback(
    async (
      targetJobId: string,
      isStale?: () => boolean,
    ): Promise<OnboardingJobSnapshot | null> => {
      try {
        const next = await getOnboardingJob(targetJobId);
        if (
          !mountedRef.current ||
          !openRef.current ||
          loadedJobIdRef.current !== targetJobId ||
          isStale?.()
        ) {
          return null;
        }
        setSnapshot(next);
        setPollError(null);
        onJobUpdatedRef.current?.(next);
        if (
          isTerminalOnboardingPhase(next.phase.phase) &&
          completedNotifiedRef.current !== targetJobId
        ) {
          completedNotifiedRef.current = targetJobId;
          onCompletedRef.current(next);
        }
        return next;
      } catch (err) {
        if (
          !mountedRef.current ||
          !openRef.current ||
          loadedJobIdRef.current !== targetJobId ||
          isStale?.()
        ) {
          return null;
        }
        setPollError(extractErrorMessage(err));
        return null;
      }
    },
    [],
  );

  useEffect(() => {
    if (!open || !jobId) return;
    if (loadedJobIdRef.current !== jobId) {
      loadedJobIdRef.current = jobId;
      completedNotifiedRef.current = null;
      stickToBottomRef.current = true;
      setSnapshot(null);
      setLastActiveStepIdx(-1);
    }
    setPollError(null);

    let cancelled = false;
    let timer: number | undefined;

    const tick = async () => {
      const snap = await fetchOnce(jobId, () => cancelled);
      if (cancelled) return;
      if (snap && isTerminalOnboardingPhase(snap.phase.phase)) {
        return;
      }
      timer = window.setTimeout(() => {
        void tick();
      }, 600);
    };

    void tick();

    return () => {
      cancelled = true;
      if (timer !== undefined) {
        window.clearTimeout(timer);
      }
    };
  }, [open, jobId, fetchOnce]);

  useEffect(() => {
    const el = logContainerRef.current;
    if (!el || !snapshot?.logs.length || !stickToBottomRef.current) return;
    el.scrollTop = el.scrollHeight;
  }, [snapshot?.logs.length]);

  async function handleCancel() {
    if (!jobId) return;
    setCancelling(true);
    setPollError(null);
    try {
      await cancelOnboarding(jobId);
      await fetchOnce(jobId);
    } catch (err) {
      setPollError(extractErrorMessage(err));
    } finally {
      setCancelling(false);
    }
  }

  async function handleOpenApp() {
    const targetAppId = snapshot?.app_id ?? appId;
    if (!targetAppId) return;
    setOpeningApp(true);
    setPollError(null);
    try {
      await launchApp(targetAppId, true);
      onClose();
    } catch (err) {
      setPollError(extractErrorMessage(err));
    } finally {
      setOpeningApp(false);
    }
  }

  async function handleRetry() {
    const targetAppId = snapshot?.app_id ?? appId;
    if (!targetAppId || !onRetry) return;
    setRetrying(true);
    setPollError(null);
    try {
      await onRetry(targetAppId);
    } catch (err) {
      setPollError(extractErrorMessage(err));
    } finally {
      setRetrying(false);
    }
  }

  const phaseKey = snapshot?.phase.phase ?? "scanning";
  const isTerminal = snapshot ? isTerminalOnboardingPhase(snapshot.phase.phase) : false;
  const activeStepIdx = stepIndexForPhase(phaseKey);

  useEffect(() => {
    if (activeStepIdx >= 0 && phaseKey !== "ready") {
      setLastActiveStepIdx(activeStepIdx);
    }
  }, [activeStepIdx, phaseKey]);

  const failedStepIdx = (() => {
    if (phaseKey !== "failed") return -1;
    if (snapshot?.dep_progress && !snapshot.dep_progress.done) return 5;
    if (snapshot?.dep_progress?.done) return 6;
    if (
      snapshot?.error?.includes("no AI provider is configured") ||
      snapshot?.error?.includes("No valid fictil.manifest.json")
    ) {
      return 4;
    }
    if (snapshot?.error?.includes("runtime provisioning failed")) return 3;
    return lastActiveStepIdx >= 0 ? lastActiveStepIdx : 4;
  })();
  const phaseLabel =
    snapshot?.phase.phase === "self_healing"
      ? t("onboarding.phases.self_healing", {
          round: snapshot.phase.round,
          maxRounds: snapshot.phase.max_rounds,
        })
      : t(`onboarding.phases.${phaseKey}`);

  const unsupportedVerdict =
    snapshot?.compatibility?.verdict.status === "unsupported"
      ? snapshot.compatibility.verdict
      : null;

  return (
    <StageOverlay
      open={open && Boolean(jobId)}
      variant="drawer"
      canDismiss
      lightDismiss
      labelledBy={titleId}
      initialFocusRef={titleRef}
      onClose={onClose}
    >
      <div
        className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4"
        style={{ borderColor: "var(--fictil-border)" }}
      >
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <h1 ref={titleRef} id={titleId} tabIndex={-1} className="text-lg font-bold tracking-tight">
              {t("onboarding.title")}
            </h1>
            <span
              className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
              style={
                phaseKey === "ready"
                  ? {
                      backgroundColor: "var(--fictil-sage-soft)",
                      color: "var(--fictil-sage)",
                    }
                  : phaseKey === "failed" || phaseKey === "unsupported"
                    ? {
                        backgroundColor: "var(--fictil-danger-soft)",
                        color: "var(--fictil-danger)",
                      }
                    : phaseKey === "cancelled"
                      ? {
                          backgroundColor: "var(--fictil-surface-muted)",
                          color: "var(--fictil-ink-muted)",
                        }
                      : {
                          backgroundColor: "var(--fictil-accent-soft)",
                          color: "var(--fictil-accent)",
                        }
              }
            >
              {!isTerminal && phaseKey !== "awaiting_install_plan" && (
                <RefreshIcon className="h-3 w-3 animate-spin" />
              )}
              {phaseKey === "ready" && <CheckIcon className="h-3 w-3" />}
              <span>{phaseLabel}</span>
            </span>
            {snapshot?.trust_mode && phaseKey !== "awaiting_install_plan" && (
              <span
                className="inline-flex items-center rounded-full px-2.5 py-0.5 text-[11px] font-medium"
                style={{
                  backgroundColor: "var(--fictil-surface-muted)",
                  color: "var(--fictil-ink-muted)",
                }}
              >
                {t(`onboarding.preInstall.modes.${snapshot.trust_mode}.title`)}
              </span>
            )}
          </div>
          <p className="font-mono-tech mt-1 truncate text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("onboarding.appLabel")}: {snapshot?.app_id ?? appId ?? "—"} ·{" "}
            {t("onboarding.jobLabel")}: {jobId ? jobId.slice(0, 8) : "—"}
          </p>
        </div>

        <button
          type="button"
          aria-label={t("onboarding.closeDrawer")}
          onClick={onClose}
          className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface-muted)",
          }}
        >
          <CloseIcon className="h-4 w-4" />
        </button>
      </div>

      <div ref={bodyRef} className="fictil-scroll flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-5 py-5">
        <div className="shrink-0 space-y-4">
        {/* Step Progress Indicator (frameless horizontal stepper) */}
        <ol
          className="grid grid-cols-4 gap-y-3 py-1 sm:grid-cols-8"
          aria-label={t("onboarding.title")}
        >
          {STEP_SEQUENCE.map((step, idx) => {
            const isErrorStep =
              (phaseKey === "unsupported" && idx === 0) ||
              (failedStepIdx !== -1 && idx === failedStepIdx);
            const done =
              phaseKey === "ready" ||
              (activeStepIdx > idx && activeStepIdx !== -1) ||
              (failedStepIdx !== -1 && idx < failedStepIdx);
            const current = activeStepIdx === idx && phaseKey !== "ready";
            const leftLineColor = isErrorStep
              ? "var(--fictil-danger)"
              : done || current
                ? "var(--fictil-sage)"
                : "var(--fictil-border)";
            const rightLineColor = done
              ? "var(--fictil-sage)"
              : "var(--fictil-border)";
            return (
              <li
                key={step}
                aria-current={current || isErrorStep ? "step" : undefined}
                className="relative flex flex-col items-center text-center"
              >
                {idx > 0 && (
                  <span
                    aria-hidden="true"
                    className={`pointer-events-none absolute left-0 right-1/2 top-[11px] h-[1.5px] ${
                      idx === 4 ? "hidden sm:block" : ""
                    }`}
                    style={{ backgroundColor: leftLineColor }}
                  />
                )}
                {idx < STEP_SEQUENCE.length - 1 && (
                  <span
                    aria-hidden="true"
                    className={`pointer-events-none absolute left-1/2 right-0 top-[11px] h-[1.5px] ${
                      idx === 3 ? "hidden sm:block" : ""
                    }`}
                    style={{ backgroundColor: rightLineColor }}
                  />
                )}
                <span
                  className="relative z-10 flex h-6 w-6 items-center justify-center rounded-full text-[11px] font-bold transition"
                  style={
                    isErrorStep
                      ? {
                          backgroundColor: "var(--fictil-danger)",
                          color: "var(--fictil-danger-ink)",
                          boxShadow: "0 0 0 3px var(--fictil-danger-soft)",
                        }
                      : current
                        ? {
                            backgroundColor: "var(--fictil-accent)",
                            color: "var(--fictil-accent-ink)",
                            boxShadow: "0 0 0 3px var(--fictil-accent-soft)",
                          }
                        : done
                          ? {
                              backgroundColor: "var(--fictil-sage)",
                              color: "var(--fictil-surface)",
                            }
                          : {
                              backgroundColor: "var(--fictil-surface)",
                              border: "1.5px solid var(--fictil-border-strong)",
                              color: "var(--fictil-ink-muted)",
                            }
                  }
                >
                  {done ? <CheckIcon className="h-3 w-3" /> : idx + 1}
                </span>
                <span
                  className={`mt-1.5 px-0.5 text-[11px] leading-tight ${
                    current || isErrorStep
                      ? "font-semibold"
                      : done
                        ? "font-medium"
                        : "font-normal"
                  }`}
                  style={{
                    color: isErrorStep
                      ? "var(--fictil-danger)"
                      : current
                        ? "var(--fictil-accent)"
                        : done
                          ? "var(--fictil-sage)"
                          : "var(--fictil-ink-muted)",
                  }}
                >
                  {t(`onboarding.phases.${step}`)}
                </span>
              </li>
            );
          })}
        </ol>

        {pollError && (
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
            <span>{pollError}</span>
          </div>
        )}

        {/* Friendly Tier 2+ Unsupported Card */}
        {unsupportedVerdict && (
          <section
            className="rounded-2xl border p-4 sm:p-5"
            style={{
              backgroundColor: "var(--fictil-danger-soft)",
              borderColor: "var(--fictil-danger)",
            }}
          >
            <div className="flex items-start gap-2.5">
              <AlertIcon className="mt-0.5 h-5 w-5 shrink-0" style={{ color: "var(--fictil-danger)" }} />
              <div className="min-w-0 flex-1 space-y-2">
                <h2 className="text-sm font-bold" style={{ color: "var(--fictil-danger)" }}>
                  {t("onboarding.unsupported.title")}
                </h2>
                <p className="text-sm leading-relaxed" style={{ color: "var(--fictil-ink)" }}>
                  {isEn ? unsupportedVerdict.reason_en : unsupportedVerdict.reason_zh}
                </p>
                {unsupportedVerdict.detected_blockers.length > 0 && (
                  <div className="space-y-1">
                    <p className="text-[11px] font-semibold" style={{ color: "var(--fictil-ink-muted)" }}>
                      {t("onboarding.unsupported.blockersLabel")}
                    </p>
                    <div className="flex flex-wrap gap-1.5">
                      {unsupportedVerdict.detected_blockers.map((blocker) => (
                        <span
                          key={blocker}
                          className="font-mono-tech rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                          style={{
                            backgroundColor: "var(--fictil-surface)",
                            color: "var(--fictil-danger)",
                          }}
                        >
                          {blocker}
                        </span>
                      ))}
                    </div>
                  </div>
                )}
                <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                  {t("onboarding.unsupported.hint")}
                </p>
              </div>
            </div>
          </section>
        )}

        {/* Inline Pre-Install Review & Mode Picker Card */}
        {snapshot?.pending_install_plan && jobId && (
          <PreInstallReviewCard
            jobId={jobId}
            plan={snapshot.pending_install_plan}
            onSubmitted={() => {
              void fetchOnce(jobId);
            }}
          />
        )}

        {/* Inline Approval Card */}
        {snapshot?.pending_approval && jobId && (
          <ApprovalCard
            jobId={jobId}
            request={snapshot.pending_approval}
            onResolved={() => {
              void fetchOnce(jobId);
            }}
          />
        )}

        {/* Inline Secrets Required Prompt */}
        {snapshot?.pending_secrets && jobId && (
          <section
            className="rounded-2xl border p-4 sm:p-5"
            style={{
              backgroundColor: "var(--fictil-accent-soft)",
              borderColor: "var(--fictil-accent)",
            }}
          >
            <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
              <div className="flex items-start gap-2.5">
                <ShieldKeyIcon
                  className="mt-0.5 h-5 w-5 shrink-0"
                  style={{ color: "var(--fictil-accent)" }}
                />
                <div>
                  <h2 className="text-sm font-bold">{t("onboarding.secretsPrompt.title")}</h2>
                  <p className="mt-1 text-xs leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("onboarding.secretsPrompt.description", {
                      count: snapshot.pending_secrets.length,
                    })}
                  </p>
                </div>
              </div>
              <button
                type="button"
                onClick={() =>
                  onOpenSecrets(jobId, snapshot.app_id, snapshot.pending_secrets ?? [])
                }
                className="min-h-10 shrink-0 rounded-xl px-4 py-2 text-xs font-semibold"
                style={{
                  backgroundColor: "var(--fictil-accent)",
                  color: "var(--fictil-accent-ink)",
                }}
              >
                {t("onboarding.secretsPrompt.action")}
              </button>
            </div>
          </section>
        )}

        {/* Ready Banner */}
        {phaseKey === "ready" && (
          <section
            role="status"
            className="rounded-2xl border p-4"
            style={{
              backgroundColor: "var(--fictil-sage-soft)",
              borderColor: "var(--fictil-sage)",
            }}
          >
            <div className="flex items-center gap-2 text-sm font-bold" style={{ color: "var(--fictil-sage)" }}>
              <CheckIcon className="h-4 w-4" />
              <span>{t("onboarding.ready.title")}</span>
            </div>
            {snapshot?.origin && (
              <p className="font-mono-tech mt-2 text-xs" style={{ color: "var(--fictil-ink)" }}>
                {t("onboarding.ready.originLabel")}: {snapshot.origin}
              </p>
            )}
          </section>
        )}

        {/* Failed Banner */}
        {phaseKey === "failed" && snapshot?.error && (() => {
          const needsAiProvider = snapshot.error.includes("no AI provider is configured");
          return (
            <section
              role="alert"
              className="rounded-2xl border p-4 sm:p-5"
              style={{
                backgroundColor: needsAiProvider
                  ? "var(--fictil-amber-soft)"
                  : "var(--fictil-danger-soft)",
                borderColor: needsAiProvider ? "var(--fictil-amber)" : "var(--fictil-danger)",
              }}
            >
              {needsAiProvider ? (
                <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
                  <div className="min-w-0 space-y-1">
                    <h2 className="text-sm font-bold" style={{ color: "var(--fictil-amber)" }}>
                      {t("onboarding.aiProviderRequired.title")}
                    </h2>
                    <p className="text-xs leading-relaxed" style={{ color: "var(--fictil-ink)" }}>
                      {t("onboarding.aiProviderRequired.description")}
                    </p>
                  </div>
                  {onOpenAiSettings && (
                    <button
                      type="button"
                      onClick={onOpenAiSettings}
                      className="inline-flex min-h-10 shrink-0 items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold transition"
                      style={{
                        backgroundColor: "var(--fictil-accent)",
                        color: "var(--fictil-accent-ink)",
                      }}
                    >
                      <SettingsIcon className="h-4 w-4" />
                      <span>{t("onboarding.aiProviderRequired.action")}</span>
                    </button>
                  )}
                </div>
              ) : (
                <>
                  <h2 className="text-sm font-bold" style={{ color: "var(--fictil-danger)" }}>
                    {t("onboarding.failedTitle")}
                  </h2>
                  <p className="font-mono-tech mt-1.5 whitespace-pre-wrap break-words text-xs">
                    {snapshot.error}
                  </p>
                </>
              )}
            </section>
          );
        })()}

        {/* Cancelled Banner */}
        {phaseKey === "cancelled" && (
          <section
            className="rounded-2xl border p-4 text-sm font-medium"
            style={{
              backgroundColor: "var(--fictil-surface-muted)",
              borderColor: "var(--fictil-border)",
              color: "var(--fictil-ink-muted)",
            }}
          >
            {t("onboarding.cancelledTitle")}
          </section>
        )}

        {/* Live Dependency Install Progress Card */}
        {snapshot?.dep_progress && (() => {
          const dp = snapshot.dep_progress;
          const installedInList = dp.packages.filter((p) => p.state === "installed").length;
          const totalForPct = dp.resolved > 0 ? dp.resolved : dp.declared_total;
          const doneForPct = dp.resolved > 0 ? dp.added : installedInList;
          const pct =
            dp.done
              ? 100
              : totalForPct > 0 && doneForPct > 0
                ? Math.max(4, Math.min(99, Math.round((doneForPct / totalForPct) * 100)))
                : null;
          const sortedPackages = [...dp.packages].sort((a, b) => {
            const rank = (s: typeof a.state) =>
              s === "downloading" ? 0 : s === "installed" ? 1 : 2;
            const diff = rank(a.state) - rank(b.state);
            return diff !== 0 ? diff : a.name.localeCompare(b.name);
          });
          const isDepDone = dp.done;
          const isDepFailed = !dp.done && phaseKey === "failed";
          const isDepCancelled = !dp.done && phaseKey === "cancelled";
          const isInstallingNow = phaseKey === "installing_deps" && !dp.done;

          return (
            <section
              className="space-y-3 rounded-2xl border p-4"
              style={{
                backgroundColor: "var(--fictil-surface)",
                borderColor: isDepFailed
                  ? "color-mix(in oklab, var(--fictil-danger) 55%, var(--fictil-border))"
                  : isInstallingNow
                    ? "color-mix(in oklab, var(--fictil-accent) 42%, var(--fictil-border))"
                    : "var(--fictil-border)",
              }}
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-2">
                  {isInstallingNow ? (
                    <RefreshIcon
                      className="h-4 w-4 shrink-0 motion-safe:animate-spin"
                      style={{ color: "var(--fictil-accent)" }}
                    />
                  ) : isDepDone ? (
                    <CheckIcon
                      className="h-4 w-4 shrink-0"
                      style={{ color: "var(--fictil-sage)" }}
                    />
                  ) : isDepFailed ? (
                    <AlertIcon
                      className="h-4 w-4 shrink-0"
                      style={{ color: "var(--fictil-danger)" }}
                    />
                  ) : (
                    <AlertIcon
                      className="h-4 w-4 shrink-0"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    />
                  )}
                  <h2 className="text-xs font-bold">{t("onboarding.deps.title")}</h2>
                  <code
                    className="font-mono-tech truncate rounded-md px-2 py-0.5 text-[11px]"
                    style={{
                      backgroundColor: "var(--fictil-surface-muted)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    {dp.active_command}
                  </code>
                </div>
                <span
                  className="font-mono-tech shrink-0 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                  style={
                    isDepDone
                      ? {
                          backgroundColor: "var(--fictil-sage-soft)",
                          color: "var(--fictil-sage)",
                        }
                      : isDepFailed
                        ? {
                            backgroundColor: "var(--fictil-danger-soft)",
                            color: "var(--fictil-danger)",
                          }
                        : isDepCancelled
                          ? {
                              backgroundColor: "var(--fictil-surface-muted)",
                              color: "var(--fictil-ink-muted)",
                            }
                          : {
                              backgroundColor: "var(--fictil-accent-soft)",
                              color: "var(--fictil-accent)",
                            }
                  }
                >
                  {isDepDone
                    ? t("onboarding.deps.done")
                    : isDepFailed
                      ? t("onboarding.deps.failed")
                      : isDepCancelled
                        ? t("onboarding.deps.cancelled")
                        : pct !== null
                          ? `${pct}%`
                          : t("onboarding.deps.resolving")}
                </span>
              </div>

              {/* Progress bar */}
              <div
                className="h-2 w-full overflow-hidden rounded-full"
                style={{ backgroundColor: "var(--fictil-surface-muted)" }}
              >
                <div
                  className={`h-full rounded-full transition-all duration-200 ${
                    pct === null && isInstallingNow ? "animate-pulse" : ""
                  }`}
                  style={{
                    width:
                      pct !== null
                        ? `${pct}%`
                        : isDepFailed || isDepCancelled
                          ? "100%"
                          : "35%",
                    backgroundColor: isDepDone
                      ? "var(--fictil-sage)"
                      : isDepFailed
                        ? "var(--fictil-danger)"
                        : isDepCancelled
                          ? "var(--fictil-ink-muted)"
                          : "var(--fictil-accent)",
                  }}
                />
              </div>

              {/* Live metrics */}
              <div className="flex flex-wrap gap-1.5 text-[11px]">
                {dp.declared_total > 0 && (
                  <span
                    className="font-mono-tech rounded-full px-2 py-0.5 font-medium"
                    style={{
                      backgroundColor: "var(--fictil-surface-muted)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    {t("onboarding.deps.declared", { count: dp.declared_total })}
                  </span>
                )}
                {dp.resolved > 0 && (
                  <span
                    className="font-mono-tech rounded-full px-2 py-0.5 font-medium"
                    style={{
                      backgroundColor: "var(--fictil-accent-soft)",
                      color: "var(--fictil-accent)",
                    }}
                  >
                    {t("onboarding.deps.resolved", { count: dp.resolved })}
                  </span>
                )}
                {dp.reused > 0 && (
                  <span
                    className="font-mono-tech rounded-full px-2 py-0.5 font-medium"
                    style={{
                      backgroundColor: "var(--fictil-sage-soft)",
                      color: "var(--fictil-sage)",
                    }}
                  >
                    {t("onboarding.deps.reused", { count: dp.reused })}
                  </span>
                )}
                {dp.downloaded > 0 && (
                  <span
                    className="font-mono-tech rounded-full px-2 py-0.5 font-medium"
                    style={{
                      backgroundColor: "var(--fictil-amber-soft)",
                      color: "var(--fictil-amber)",
                    }}
                  >
                    {t("onboarding.deps.downloaded", { count: dp.downloaded })}
                  </span>
                )}
                {dp.added > 0 && (
                  <span
                    className="font-mono-tech rounded-full px-2 py-0.5 font-medium"
                    style={{
                      backgroundColor: "var(--fictil-sage-soft)",
                      color: "var(--fictil-sage)",
                    }}
                  >
                    {t("onboarding.deps.added", { count: dp.added })}
                  </span>
                )}
              </div>

              {dp.active_item && !dp.done && (
                <p
                  className="font-mono-tech truncate text-[11px]"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {dp.active_item}
                </p>
              )}

              {/* Dependency package list */}
              {sortedPackages.length > 0 && (
                <details open={isInstallingNow}>
                  <summary
                    className="fictil-summary flex items-center justify-between text-[11px] font-semibold"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    <span>
                      {t("onboarding.deps.packageListTitle", {
                        installed: installedInList,
                        total: sortedPackages.length,
                      })}
                    </span>
                  </summary>
                  <ul className="fictil-pill-scroll mt-2 grid max-h-[clamp(10rem,24dvh,20rem)] grid-cols-1 gap-1.5 overflow-y-auto pe-1 sm:grid-cols-2">
                    {sortedPackages.map((pkg) => (
                      <li
                        key={pkg.name}
                        className="flex items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-[11px]"
                        style={{
                          borderColor:
                            pkg.state === "downloading"
                              ? "color-mix(in oklab, var(--fictil-accent) 45%, transparent)"
                              : "var(--fictil-border)",
                          backgroundColor:
                            pkg.state === "installed"
                              ? "color-mix(in oklab, var(--fictil-sage-soft) 55%, var(--fictil-surface))"
                              : pkg.state === "downloading"
                                ? "var(--fictil-accent-soft)"
                                : "var(--fictil-surface-muted)",
                        }}
                      >
                        <span className="flex min-w-0 items-center gap-1.5">
                          {pkg.state === "installed" ? (
                            <CheckIcon
                              className="h-3 w-3 shrink-0"
                              style={{ color: "var(--fictil-sage)" }}
                            />
                          ) : pkg.state === "downloading" ? (
                            <RefreshIcon
                              className="h-3 w-3 shrink-0 motion-safe:animate-spin"
                              style={{ color: "var(--fictil-accent)" }}
                            />
                          ) : (
                            <span
                              aria-hidden="true"
                              className="h-1.5 w-1.5 shrink-0 rounded-full"
                              style={{ backgroundColor: "var(--fictil-ink-muted)", opacity: 0.45 }}
                            />
                          )}
                          <span className="font-mono-tech truncate font-medium">
                            {pkg.name}
                          </span>
                        </span>
                        {pkg.version && (
                          <span
                            className="font-mono-tech shrink-0 text-[10px]"
                            style={{ color: "var(--fictil-ink-muted)" }}
                          >
                            {pkg.version}
                          </span>
                        )}
                      </li>
                    ))}
                  </ul>
                </details>
              )}
            </section>
          );
        })()}
        </div>

        {/* Redacted Log Stream */}
        <section className="flex min-h-56 flex-1 flex-col gap-2">
          <h2 className="shrink-0 text-xs font-semibold uppercase tracking-wide" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("onboarding.logsTitle")}
          </h2>
          <div
            ref={logContainerRef}
            onScroll={(e) => {
              const el = e.currentTarget;
              stickToBottomRef.current =
                el.scrollHeight - el.scrollTop - el.clientHeight <= 48;
            }}
            className="fictil-scroll font-mono-tech min-h-44 flex-1 overflow-y-auto rounded-2xl border p-3.5 text-[11px] leading-relaxed"
            style={{
              backgroundColor: "var(--fictil-surface-muted)",
              borderColor: "var(--fictil-border)",
            }}
          >
            {!snapshot || snapshot.logs.length === 0 ? (
              <p style={{ color: "var(--fictil-ink-muted)" }}>{t("onboarding.logsEmpty")}</p>
            ) : (
              snapshot.logs.map((line, i) => (
                <div key={i} className="whitespace-pre-wrap break-words">
                  {line}
                </div>
              ))
            )}
          </div>
        </section>

        {!isTerminal && (
          <p className="shrink-0 text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("onboarding.keepRunningHint")}
          </p>
        )}
      </div>

      <div
        className="flex shrink-0 flex-wrap items-center justify-between gap-2.5 border-t px-5 py-3.5"
        style={{
          borderColor: "var(--fictil-border)",
          backgroundColor: "var(--fictil-surface-muted)",
        }}
      >
        <div>
          {!isTerminal && jobId && (
            <button
              type="button"
              disabled={cancelling}
              onClick={() => void handleCancel()}
              className="min-h-10 rounded-xl border px-4 py-2 text-xs font-semibold transition disabled:opacity-60"
              style={{
                borderColor: "var(--fictil-danger)",
                backgroundColor: "var(--fictil-surface)",
                color: "var(--fictil-danger)",
              }}
            >
              {cancelling ? t("onboarding.cancelling") : t("onboarding.cancelJob")}
            </button>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={onClose}
            className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
            }}
          >
            {isTerminal ? t("common.done") : t("onboarding.closeDrawer")}
          </button>
          {canTroubleshootFromPhase(phaseKey) &&
            onTroubleshootWithAi &&
            (snapshot?.app_id ?? appId) && (
              <button
                type="button"
                onClick={() => {
                  const targetAppId = snapshot?.app_id ?? appId;
                  if (targetAppId) {
                    onTroubleshootWithAi(targetAppId, phaseKey);
                  }
                }}
                className="fictil-glass-btn-accent inline-flex min-h-10 items-center gap-1.5 rounded-xl px-4 py-2 text-sm font-semibold transition"
              >
                <SparkIcon className="h-4 w-4 shrink-0" />
                <span>{t("studioAssistant.troubleshoot.drawerAction")}</span>
              </button>
            )}
          {(phaseKey === "failed" || phaseKey === "cancelled") && onRetry && (snapshot?.app_id ?? appId) && (
            <button
              type="button"
              disabled={retrying}
              onClick={() => void handleRetry()}
              className="inline-flex min-h-10 items-center gap-1.5 rounded-xl px-4 py-2 text-sm font-semibold transition disabled:opacity-60"
              style={{
                backgroundColor: "var(--fictil-accent)",
                color: "var(--fictil-accent-ink)",
              }}
            >
              <RefreshIcon className={`h-4 w-4 ${retrying ? "motion-safe:animate-spin" : ""}`} />
              <span>{retrying ? t("onboarding.retrying") : t("onboarding.retryJob")}</span>
            </button>
          )}
          {phaseKey === "ready" && (
            <button
              type="button"
              disabled={openingApp}
              onClick={() => void handleOpenApp()}
              className="inline-flex min-h-10 items-center gap-1.5 rounded-xl px-4 py-2 text-sm font-semibold transition disabled:opacity-60"
              style={{
                backgroundColor: "var(--fictil-accent)",
                color: "var(--fictil-accent-ink)",
              }}
            >
              <LaunchIcon className="h-4 w-4" />
              <span>{t("onboarding.ready.openApp")}</span>
            </button>
          )}
        </div>
      </div>
    </StageOverlay>
  );
}
