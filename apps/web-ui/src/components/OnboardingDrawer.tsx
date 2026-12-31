import { useCallback, useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApprovalCard } from "./ApprovalCard";
import {
  AlertIcon,
  CheckIcon,
  CloseIcon,
  LaunchIcon,
  RefreshIcon,
  SettingsIcon,
  ShieldKeyIcon,
} from "./Icons";
import {
  cancelOnboarding,
  extractErrorMessage,
  getOnboardingJob,
  isTerminalOnboardingPhase,
  launchApp,
} from "../lib/kilnApi";
import type { OnboardingJobSnapshot, OnboardingPhase } from "../lib/kilnApi";

const STEP_SEQUENCE = [
  "scanning",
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
    case "awaiting_secrets":
      return 1;
    case "provisioning_runtimes":
      return 2;
    case "configuring_with_ai":
      return 3;
    case "installing_deps":
      return 4;
    case "launching":
    case "self_healing":
      return 5;
    case "ready":
      return 6;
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
}: OnboardingDrawerProps) {
  const { t, i18n } = useTranslation();
  const isEn = i18n.language === "en";

  const dialogRef = useRef<HTMLDialogElement | null>(null);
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
  const [pollError, setPollError] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [openingApp, setOpeningApp] = useState(false);

  const titleId = useId();

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    if (open && jobId) {
      if (!dialog.open) {
        dialog.showModal();
        titleRef.current?.focus({ preventScroll: true });
      }
      if (bodyRef.current) {
        bodyRef.current.scrollTop = 0;
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open, jobId]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const onDialogClose = () => {
      dialog.returnValue = "";
      if (open) {
        onClose();
      }
    };
    dialog.addEventListener("close", onDialogClose);
    return () => {
      dialog.removeEventListener("close", onDialogClose);
    };
  }, [open, onClose]);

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
      dialogRef.current?.close();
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
    <dialog
      ref={dialogRef}
      aria-labelledby={titleId}
      className="kiln-drawer"
      {...({ closedby: "closerequest" } as Record<string, string>)}
    >
      <div
        className="flex items-start justify-between gap-4 border-b px-5 py-4"
        style={{ borderColor: "var(--kiln-border)" }}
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
                      backgroundColor: "var(--kiln-sage-soft)",
                      color: "var(--kiln-sage)",
                    }
                  : phaseKey === "failed" || phaseKey === "unsupported"
                    ? {
                        backgroundColor: "var(--kiln-danger-soft)",
                        color: "var(--kiln-danger)",
                      }
                    : phaseKey === "cancelled"
                      ? {
                          backgroundColor: "var(--kiln-surface-muted)",
                          color: "var(--kiln-ink-muted)",
                        }
                      : {
                          backgroundColor: "var(--kiln-accent-soft)",
                          color: "var(--kiln-accent)",
                        }
              }
            >
              {!isTerminal && <RefreshIcon className="h-3 w-3 animate-spin" />}
              {phaseKey === "ready" && <CheckIcon className="h-3 w-3" />}
              <span>{phaseLabel}</span>
            </span>
          </div>
          <p className="font-mono-tech mt-1 truncate text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("onboarding.appLabel")}: {snapshot?.app_id ?? appId ?? "—"} ·{" "}
            {t("onboarding.jobLabel")}: {jobId ? jobId.slice(0, 8) : "—"}
          </p>
        </div>

        <button
          type="button"
          aria-label={t("onboarding.closeDrawer")}
          onClick={() => dialogRef.current?.close()}
          className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface-muted)",
          }}
        >
          <CloseIcon className="h-4 w-4" />
        </button>
      </div>

      <div ref={bodyRef} className="min-h-0 flex-1 space-y-5 overflow-y-auto px-5 py-5">
        {/* Step Progress Indicator */}
        <ol className="grid grid-cols-4 gap-1.5 sm:grid-cols-7" aria-label={t("onboarding.title")}>
          {STEP_SEQUENCE.map((step, idx) => {
            const blockedAtScan = phaseKey === "unsupported" && idx === 0;
            const done = phaseKey === "ready" || (activeStepIdx > idx && activeStepIdx !== -1);
            const current = activeStepIdx === idx && phaseKey !== "ready";
            return (
              <li
                key={step}
                aria-current={current || blockedAtScan ? "step" : undefined}
                className="flex flex-col items-center gap-1 rounded-xl px-1 py-2 text-center"
                style={{
                  backgroundColor: blockedAtScan
                    ? "var(--kiln-danger-soft)"
                    : current
                      ? "var(--kiln-accent-soft)"
                      : done
                        ? "var(--kiln-sage-soft)"
                        : "var(--kiln-surface-muted)",
                }}
              >
                <span
                  className="flex h-5 w-5 items-center justify-center rounded-full text-[10px] font-bold"
                  style={{
                    backgroundColor: blockedAtScan
                      ? "var(--kiln-danger)"
                      : current
                        ? "var(--kiln-accent)"
                        : done
                          ? "var(--kiln-sage)"
                          : "var(--kiln-surface)",
                    color: blockedAtScan
                      ? "var(--kiln-danger-ink)"
                      : current
                        ? "var(--kiln-accent-ink)"
                        : done
                          ? "var(--kiln-surface)"
                          : "var(--kiln-ink-muted)",
                  }}
                >
                  {done ? <CheckIcon className="h-3 w-3" /> : idx + 1}
                </span>
                <span
                  className="text-[10px] font-medium leading-tight"
                  style={{
                    color: blockedAtScan
                      ? "var(--kiln-danger)"
                      : current
                        ? "var(--kiln-accent)"
                        : done
                          ? "var(--kiln-sage)"
                          : "var(--kiln-ink-muted)",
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
              backgroundColor: "var(--kiln-danger-soft)",
              borderColor: "var(--kiln-danger)",
              color: "var(--kiln-danger)",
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
              backgroundColor: "var(--kiln-danger-soft)",
              borderColor: "var(--kiln-danger)",
            }}
          >
            <div className="flex items-start gap-2.5">
              <AlertIcon className="mt-0.5 h-5 w-5 shrink-0" style={{ color: "var(--kiln-danger)" }} />
              <div className="min-w-0 flex-1 space-y-2">
                <h2 className="text-sm font-bold" style={{ color: "var(--kiln-danger)" }}>
                  {t("onboarding.unsupported.title")}
                </h2>
                <p className="text-sm leading-relaxed" style={{ color: "var(--kiln-ink)" }}>
                  {isEn ? unsupportedVerdict.reason_en : unsupportedVerdict.reason_zh}
                </p>
                {unsupportedVerdict.detected_blockers.length > 0 && (
                  <div className="space-y-1">
                    <p className="text-[11px] font-semibold" style={{ color: "var(--kiln-ink-muted)" }}>
                      {t("onboarding.unsupported.blockersLabel")}
                    </p>
                    <div className="flex flex-wrap gap-1.5">
                      {unsupportedVerdict.detected_blockers.map((blocker) => (
                        <span
                          key={blocker}
                          className="font-mono-tech rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                          style={{
                            backgroundColor: "var(--kiln-surface)",
                            color: "var(--kiln-danger)",
                          }}
                        >
                          {blocker}
                        </span>
                      ))}
                    </div>
                  </div>
                )}
                <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("onboarding.unsupported.hint")}
                </p>
              </div>
            </div>
          </section>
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
              backgroundColor: "var(--kiln-accent-soft)",
              borderColor: "var(--kiln-accent)",
            }}
          >
            <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
              <div className="flex items-start gap-2.5">
                <ShieldKeyIcon
                  className="mt-0.5 h-5 w-5 shrink-0"
                  style={{ color: "var(--kiln-accent)" }}
                />
                <div>
                  <h2 className="text-sm font-bold">{t("onboarding.secretsPrompt.title")}</h2>
                  <p className="mt-1 text-xs leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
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
                  backgroundColor: "var(--kiln-accent)",
                  color: "var(--kiln-accent-ink)",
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
              backgroundColor: "var(--kiln-sage-soft)",
              borderColor: "var(--kiln-sage)",
            }}
          >
            <div className="flex items-center gap-2 text-sm font-bold" style={{ color: "var(--kiln-sage)" }}>
              <CheckIcon className="h-4 w-4" />
              <span>{t("onboarding.ready.title")}</span>
            </div>
            {snapshot?.origin && (
              <p className="font-mono-tech mt-2 text-xs" style={{ color: "var(--kiln-ink)" }}>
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
                  ? "var(--kiln-amber-soft)"
                  : "var(--kiln-danger-soft)",
                borderColor: needsAiProvider ? "var(--kiln-amber)" : "var(--kiln-danger)",
              }}
            >
              {needsAiProvider ? (
                <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
                  <div className="min-w-0 space-y-1">
                    <h2 className="text-sm font-bold" style={{ color: "var(--kiln-amber)" }}>
                      {t("onboarding.aiProviderRequired.title")}
                    </h2>
                    <p className="text-xs leading-relaxed" style={{ color: "var(--kiln-ink)" }}>
                      {t("onboarding.aiProviderRequired.description")}
                    </p>
                  </div>
                  {onOpenAiSettings && (
                    <button
                      type="button"
                      onClick={onOpenAiSettings}
                      className="inline-flex min-h-10 shrink-0 items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold transition"
                      style={{
                        backgroundColor: "var(--kiln-accent)",
                        color: "var(--kiln-accent-ink)",
                      }}
                    >
                      <SettingsIcon className="h-4 w-4" />
                      <span>{t("onboarding.aiProviderRequired.action")}</span>
                    </button>
                  )}
                </div>
              ) : (
                <>
                  <h2 className="text-sm font-bold" style={{ color: "var(--kiln-danger)" }}>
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
              backgroundColor: "var(--kiln-surface-muted)",
              borderColor: "var(--kiln-border)",
              color: "var(--kiln-ink-muted)",
            }}
          >
            {t("onboarding.cancelledTitle")}
          </section>
        )}

        {/* Redacted Log Stream */}
        <section className="space-y-2">
          <h2 className="text-xs font-semibold uppercase tracking-wide" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("onboarding.logsTitle")}
          </h2>
          <div
            ref={logContainerRef}
            onScroll={(e) => {
              const el = e.currentTarget;
              stickToBottomRef.current =
                el.scrollHeight - el.scrollTop - el.clientHeight <= 48;
            }}
            className="font-mono-tech max-h-80 min-h-40 overflow-y-auto rounded-2xl border p-3.5 text-[11px] leading-relaxed"
            style={{
              backgroundColor: "var(--kiln-surface-muted)",
              borderColor: "var(--kiln-border)",
            }}
          >
            {!snapshot || snapshot.logs.length === 0 ? (
              <p style={{ color: "var(--kiln-ink-muted)" }}>{t("onboarding.logsEmpty")}</p>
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
          <p className="text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("onboarding.keepRunningHint")}
          </p>
        )}
      </div>

      <div
        className="flex flex-wrap items-center justify-between gap-2.5 border-t px-5 py-3.5"
        style={{
          borderColor: "var(--kiln-border)",
          backgroundColor: "var(--kiln-surface-muted)",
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
                borderColor: "var(--kiln-danger)",
                backgroundColor: "var(--kiln-surface)",
                color: "var(--kiln-danger)",
              }}
            >
              {cancelling ? t("onboarding.cancelling") : t("onboarding.cancelJob")}
            </button>
          )}
        </div>

        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => dialogRef.current?.close()}
            className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition"
            style={{
              borderColor: "var(--kiln-border-strong)",
              backgroundColor: "var(--kiln-surface)",
            }}
          >
            {isTerminal ? t("common.done") : t("onboarding.closeDrawer")}
          </button>
          {(phaseKey === "failed" || phaseKey === "cancelled") && onRetry && (snapshot?.app_id ?? appId) && (
            <button
              type="button"
              disabled={retrying}
              onClick={() => void handleRetry()}
              className="inline-flex min-h-10 items-center gap-1.5 rounded-xl px-4 py-2 text-sm font-semibold transition disabled:opacity-60"
              style={{
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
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
                backgroundColor: "var(--kiln-accent)",
                color: "var(--kiln-accent-ink)",
              }}
            >
              <LaunchIcon className="h-4 w-4" />
              <span>{t("onboarding.ready.openApp")}</span>
            </button>
          )}
        </div>
      </div>
    </dialog>
  );
}
