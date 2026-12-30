import { useCallback, useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  CloseIcon,
  HistoryIcon,
  RefreshIcon,
  ShieldKeyIcon,
} from "./Icons";
import {
  bindDialogLightDismiss,
  extractErrorMessage,
  listAppSnapshots,
  rollbackAppSnapshot,
} from "../lib/kilnApi";
import type { RollbackAppResult, SnapshotInfo } from "../lib/kilnApi";

interface SnapshotTimelineProps {
  appId: string;
  active: boolean;
  busy?: boolean;
  refreshToken?: number;
  onSnapshotCountChange?: (count: number) => void;
  onRollbackComplete?: (result: RollbackAppResult) => void;
}

function formatTimestamp(raw: string, locale: string): string {
  const date = new Date(raw);
  if (Number.isNaN(date.getTime())) {
    return raw;
  }
  try {
    return new Intl.DateTimeFormat(locale, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    }).format(date);
  } catch {
    return raw;
  }
}

export function SnapshotTimeline({
  appId,
  active,
  busy = false,
  refreshToken = 0,
  onSnapshotCountChange,
  onRollbackComplete,
}: SnapshotTimelineProps) {
  const { t, i18n } = useTranslation();
  const locale = i18n.language === "en" ? "en-US" : "zh-CN";

  const [snapshots, setSnapshots] = useState<SnapshotInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [resultBanner, setResultBanner] = useState<RollbackAppResult | null>(null);

  // Confirmation dialog state
  const [target, setTarget] = useState<SnapshotInfo | null>(null);
  const [restoreData, setRestoreData] = useState(false);
  const [rollingBack, setRollingBack] = useState(false);
  const [dialogError, setDialogError] = useState<string | null>(null);

  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const mountedRef = useRef(true);
  const activeAppIdRef = useRef(appId);
  const loadSeqRef = useRef(0);
  const rollbackSeqRef = useRef(0);
  const rollingBackRef = useRef(false);
  const onCountRef = useRef(onSnapshotCountChange);
  const onRollbackCompleteRef = useRef(onRollbackComplete);

  activeAppIdRef.current = appId;
  onCountRef.current = onSnapshotCountChange;
  onRollbackCompleteRef.current = onRollbackComplete;

  const titleId = useId();
  const restoreId = useId();
  const restoreDescId = useId();

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    rollingBackRef.current = rollingBack;
  }, [rollingBack]);

  const loadSnapshots = useCallback(async () => {
    const reqAppId = appId;
    const seq = ++loadSeqRef.current;
    const isStale = () =>
      !mountedRef.current ||
      activeAppIdRef.current !== reqAppId ||
      loadSeqRef.current !== seq;
    setLoading(true);
    setError(null);
    try {
      const list = await listAppSnapshots(reqAppId);
      if (isStale()) return;
      setSnapshots(list);
      onCountRef.current?.(list.length);
    } catch (err) {
      if (isStale()) return;
      setError(extractErrorMessage(err));
    } finally {
      if (!isStale()) {
        setLoading(false);
      }
    }
  }, [appId]);

  useEffect(() => {
    activeAppIdRef.current = appId;
    loadSeqRef.current += 1;
    rollbackSeqRef.current += 1;
    setSnapshots([]);
    setLoading(false);
    setRollingBack(false);
    setResultBanner(null);
    setError(null);
    setTarget(null);
    setRestoreData(false);
    setDialogError(null);
  }, [appId]);

  useEffect(() => {
    if (active || refreshToken > 0) {
      void loadSnapshots();
    }
  }, [active, refreshToken, loadSnapshots]);

  // Confirmation dialog lifecycle
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    if (target) {
      if (!dialog.open) {
        dialog.showModal();
        titleRef.current?.focus({ preventScroll: true });
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [target]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const onDialogClose = () => {
      dialog.returnValue = "";
      setTarget(null);
      setRestoreData(false);
      setDialogError(null);
    };
    const onDialogCancel = (event: Event) => {
      if (rollingBackRef.current) {
        event.preventDefault();
      }
    };
    dialog.addEventListener("close", onDialogClose);
    dialog.addEventListener("cancel", onDialogCancel);
    const cleanup = bindDialogLightDismiss(dialog, () => {
      if (!rollingBackRef.current) {
        dialog.close();
      }
    });
    return () => {
      dialog.removeEventListener("close", onDialogClose);
      dialog.removeEventListener("cancel", onDialogCancel);
      cleanup?.();
    };
  }, []);

  function openConfirm(snapshot: SnapshotInfo) {
    // Always default unchecked on every confirmation open.
    setRestoreData(false);
    setDialogError(null);
    setTarget(snapshot);
  }

  async function handleConfirmRollback() {
    if (!target || rollingBack) return;
    const reqAppId = appId;
    const seq = ++rollbackSeqRef.current;
    const isStale = () =>
      !mountedRef.current ||
      activeAppIdRef.current !== reqAppId ||
      rollbackSeqRef.current !== seq;
    setRollingBack(true);
    setDialogError(null);
    const shouldRestoreData = target.hasDataBackup && restoreData;
    try {
      const res = await rollbackAppSnapshot(reqAppId, target.rev, shouldRestoreData);
      if (isStale()) return;
      setResultBanner(res);
      dialogRef.current?.close();
      onRollbackCompleteRef.current?.(res);
      await loadSnapshots();
    } catch (err) {
      if (isStale()) return;
      setDialogError(extractErrorMessage(err));
    } finally {
      if (!isStale()) {
        setRollingBack(false);
      }
    }
  }

  return (
    <div className="space-y-3 p-3.5">
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0">
          <h2 className="text-sm font-bold">{t("timeline.title")}</h2>
          <p className="mt-0.5 text-[11px] leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("timeline.subtitle")}
          </p>
        </div>
        <button
          type="button"
          disabled={loading || rollingBack}
          onClick={() => void loadSnapshots()}
          className="inline-flex min-h-8 shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition disabled:opacity-60"
          style={{
            borderColor: "var(--kiln-border-strong)",
            backgroundColor: "var(--kiln-surface)",
          }}
        >
          <RefreshIcon className={`h-3 w-3 ${loading ? "animate-spin" : ""}`} />
          <span>{t("timeline.refresh")}</span>
        </button>
      </div>

      {resultBanner && (
        <section
          role="status"
          className="rounded-xl border p-3 text-xs"
          style={{
            backgroundColor: "var(--kiln-sage-soft)",
            borderColor: "var(--kiln-sage)",
          }}
        >
          <div className="flex items-start justify-between gap-2">
            <div className="flex items-center gap-1.5 font-semibold" style={{ color: "var(--kiln-sage)" }}>
              <CheckIcon className="h-3.5 w-3.5 shrink-0" />
              <span>
                {t("timeline.result.title", {
                  rev: resultBanner.report.targetRev.slice(0, 8),
                })}
              </span>
            </div>
            <button
              type="button"
              aria-label={t("common.close")}
              onClick={() => setResultBanner(null)}
              className="rounded p-0.5"
              style={{ color: "var(--kiln-ink-muted)" }}
            >
              <CloseIcon className="h-3.5 w-3.5" />
            </button>
          </div>
          <ul className="mt-1.5 space-y-0.5 text-[11px]" style={{ color: "var(--kiln-ink)" }}>
            {resultBanner.report.safetyRev && (
              <li className="font-mono-tech">
                {t("timeline.result.safetySnapshot", {
                  rev: resultBanner.report.safetyRev.slice(0, 8),
                })}
              </li>
            )}
            <li>
              {resultBanner.deps_synced
                ? t("timeline.result.depsSynced")
                : t("timeline.result.depsNotSynced")}
            </li>
            <li>
              {resultBanner.report.restoredData
                ? t("timeline.result.dataRestored")
                : t("timeline.result.dataKept")}
            </li>
            {resultBanner.relaunched && <li>{t("timeline.result.relaunched")}</li>}
          </ul>
          {resultBanner.rebuild_warning && (
            <p
              className="font-mono-tech mt-2 break-words rounded-lg border px-2.5 py-1.5 text-[11px]"
              style={{
                borderColor: "var(--kiln-amber)",
                backgroundColor: "var(--kiln-amber-soft)",
                color: "var(--kiln-ink)",
              }}
            >
              {resultBanner.rebuild_warning}
            </p>
          )}
        </section>
      )}

      {error && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-xl border px-3 py-2.5 text-xs"
          style={{
            borderColor: "var(--kiln-danger)",
            backgroundColor: "var(--kiln-danger-soft)",
            color: "var(--kiln-danger)",
          }}
        >
          <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
          <span className="min-w-0 flex-1 break-words">{error}</span>
        </div>
      )}

      {loading && snapshots.length === 0 ? (
        <div
          className="flex items-center justify-center gap-2 rounded-xl border py-8 text-xs"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface)",
            color: "var(--kiln-ink-muted)",
          }}
        >
          <RefreshIcon className="h-3.5 w-3.5 animate-spin" style={{ color: "var(--kiln-accent)" }} />
          <span>{t("timeline.loading")}</span>
        </div>
      ) : snapshots.length === 0 ? (
        <div
          className="flex flex-col items-center justify-center rounded-xl border px-4 py-8 text-center"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface)",
          }}
        >
          <HistoryIcon className="h-6 w-6" style={{ color: "var(--kiln-ink-muted)" }} />
          <p className="mt-2 text-xs font-semibold">{t("timeline.emptyTitle")}</p>
          <p className="mt-1 text-[11px]" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("timeline.emptyBody")}
          </p>
        </div>
      ) : (
        <ol className="space-y-2">
          {snapshots.map((snap) => (
            <li
              key={snap.rev}
              className="rounded-xl border p-3"
              style={{
                borderColor: "var(--kiln-border)",
                backgroundColor: "var(--kiln-surface)",
              }}
            >
              <div className="flex flex-wrap items-center justify-between gap-1.5">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span
                    className="font-mono-tech rounded-md px-1.5 py-0.5 text-[11px] font-semibold"
                    style={{
                      backgroundColor: "var(--kiln-surface-muted)",
                      color: "var(--kiln-ink)",
                    }}
                  >
                    {snap.shortRev}
                  </span>
                  {snap.tags.map((tag) => (
                    <span
                      key={tag}
                      className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--kiln-accent-soft)",
                        color: "var(--kiln-accent)",
                      }}
                    >
                      {tag}
                    </span>
                  ))}
                  {snap.hasDataBackup && (
                    <span
                      className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--kiln-sage-soft)",
                        color: "var(--kiln-sage)",
                      }}
                    >
                      <ShieldKeyIcon className="h-2.5 w-2.5" />
                      <span>{t("timeline.dataBackupBadge")}</span>
                    </span>
                  )}
                </div>
                <time
                  className="text-[10px]"
                  style={{ color: "var(--kiln-ink-muted)" }}
                  dateTime={snap.timestamp}
                >
                  {formatTimestamp(snap.timestamp, locale)}
                </time>
              </div>

              <p className="mt-2 break-words text-xs font-medium leading-relaxed">
                {snap.summary}
              </p>

              <div className="mt-2.5 flex justify-end">
                <button
                  type="button"
                  disabled={busy || rollingBack}
                  onClick={() => openConfirm(snap)}
                  className="inline-flex min-h-8 items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition disabled:opacity-55"
                  style={{
                    borderColor: "var(--kiln-border-strong)",
                    backgroundColor: "var(--kiln-surface-muted)",
                    color: "var(--kiln-ink)",
                  }}
                >
                  <HistoryIcon className="h-3 w-3" />
                  <span>{t("timeline.rollback")}</span>
                </button>
              </div>
            </li>
          ))}
        </ol>
      )}

      {/* Rollback Confirmation Native Dialog */}
      <dialog
        ref={dialogRef}
        aria-labelledby={titleId}
        className="kiln-dialog"
        style={{ maxWidth: "min(440px, calc(100vw - 1.5rem))" }}
        {...({ closedby: rollingBack ? "none" : "any" } as Record<string, string>)}
      >
        <div
          className="flex items-start justify-between gap-3 border-b px-5 py-4"
          style={{ borderColor: "var(--kiln-border)" }}
        >
          <h1
            ref={titleRef}
            id={titleId}
            tabIndex={-1}
            className="text-base font-bold tracking-tight"
          >
            {t("timeline.dialog.title")}
          </h1>
          <button
            type="button"
            disabled={rollingBack}
            aria-label={t("common.close")}
            onClick={() => dialogRef.current?.close()}
            className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border disabled:opacity-60"
            style={{
              borderColor: "var(--kiln-border)",
              backgroundColor: "var(--kiln-surface-muted)",
            }}
          >
            <CloseIcon className="h-3.5 w-3.5" />
          </button>
        </div>

        <div className="space-y-3.5 px-5 py-4">
          {target && (
            <>
              <p className="text-xs leading-relaxed" style={{ color: "var(--kiln-ink)" }}>
                {t("timeline.dialog.body", {
                  rev: target.shortRev,
                  summary: target.summary,
                })}
              </p>

              <div
                className="rounded-xl border p-3"
                style={{
                  borderColor: "var(--kiln-border)",
                  backgroundColor: "var(--kiln-surface-muted)",
                }}
              >
                <label
                  htmlFor={restoreId}
                  className={`flex items-start gap-2.5 text-xs font-semibold ${
                    target.hasDataBackup ? "cursor-pointer" : "cursor-not-allowed opacity-70"
                  }`}
                >
                  <input
                    id={restoreId}
                    type="checkbox"
                    checked={target.hasDataBackup ? restoreData : false}
                    disabled={!target.hasDataBackup || rollingBack}
                    aria-describedby={restoreDescId}
                    onChange={(e) => setRestoreData(e.target.checked)}
                    className="kiln-accent-check mt-0.5 h-4 w-4 shrink-0"
                  />
                  <span>{t("timeline.dialog.restoreDataLabel")}</span>
                </label>
                <p
                  id={restoreDescId}
                  className="mt-1.5 ps-6 text-[11px] leading-relaxed"
                  style={{ color: "var(--kiln-ink-muted)" }}
                >
                  {target.hasDataBackup
                    ? t("timeline.dialog.restoreDataHint")
                    : t("timeline.dialog.restoreDataDisabled")}
                </p>
              </div>
            </>
          )}

          <div className="min-h-5">
            {dialogError && (
              <p
                role="alert"
                className="flex items-center gap-1.5 text-xs font-medium"
                style={{ color: "var(--kiln-danger)" }}
              >
                <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                <span className="break-words">{dialogError}</span>
              </p>
            )}
          </div>
        </div>

        <div
          className="flex items-center justify-end gap-2 border-t px-5 py-3"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface-muted)",
          }}
        >
          <button
            type="button"
            disabled={rollingBack}
            onClick={() => dialogRef.current?.close()}
            className="min-h-9 rounded-xl border px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
            style={{
              borderColor: "var(--kiln-border-strong)",
              backgroundColor: "var(--kiln-surface)",
            }}
          >
            {t("timeline.dialog.cancel")}
          </button>
          <button
            type="button"
            disabled={rollingBack || !target}
            onClick={() => void handleConfirmRollback()}
            className="min-h-9 rounded-xl px-4 py-1.5 text-xs font-semibold transition disabled:opacity-60"
            style={{
              backgroundColor: "var(--kiln-accent)",
              color: "var(--kiln-accent-ink)",
            }}
          >
            {rollingBack ? t("timeline.dialog.rollingBack") : t("timeline.dialog.confirm")}
          </button>
        </div>
      </dialog>
    </div>
  );
}
