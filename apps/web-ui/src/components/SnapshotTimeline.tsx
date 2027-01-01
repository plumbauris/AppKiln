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
import { StageOverlay } from "./StageOverlay";
import {
  extractErrorMessage,
  listAppSnapshots,
  rollbackAppSnapshot,
} from "../lib/fictilApi";
import type { RollbackAppResult, SnapshotInfo } from "../lib/fictilApi";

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

  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const mountedRef = useRef(true);
  const activeAppIdRef = useRef(appId);
  const loadSeqRef = useRef(0);
  const rollbackSeqRef = useRef(0);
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

  const closeConfirm = useCallback(() => {
    setTarget(null);
    setRestoreData(false);
    setDialogError(null);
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
      closeConfirm();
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
          <p className="mt-0.5 text-[11px] leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("timeline.subtitle")}
          </p>
        </div>
        <button
          type="button"
          disabled={loading || rollingBack}
          onClick={() => void loadSnapshots()}
          className="inline-flex min-h-8 shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition disabled:opacity-60"
          style={{
            borderColor: "var(--fictil-border-strong)",
            backgroundColor: "var(--fictil-surface)",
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
            backgroundColor: "var(--fictil-sage-soft)",
            borderColor: "var(--fictil-sage)",
          }}
        >
          <div className="flex items-start justify-between gap-2">
            <div className="flex items-center gap-1.5 font-semibold" style={{ color: "var(--fictil-sage)" }}>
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
              style={{ color: "var(--fictil-ink-muted)" }}
            >
              <CloseIcon className="h-3.5 w-3.5" />
            </button>
          </div>
          <ul className="mt-1.5 space-y-0.5 text-[11px]" style={{ color: "var(--fictil-ink)" }}>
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
                borderColor: "var(--fictil-amber)",
                backgroundColor: "var(--fictil-amber-soft)",
                color: "var(--fictil-ink)",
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
            borderColor: "var(--fictil-danger)",
            backgroundColor: "var(--fictil-danger-soft)",
            color: "var(--fictil-danger)",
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
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface)",
            color: "var(--fictil-ink-muted)",
          }}
        >
          <RefreshIcon className="h-3.5 w-3.5 animate-spin" style={{ color: "var(--fictil-accent)" }} />
          <span>{t("timeline.loading")}</span>
        </div>
      ) : snapshots.length === 0 ? (
        <div
          className="flex flex-col items-center justify-center rounded-xl border px-4 py-8 text-center"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface)",
          }}
        >
          <HistoryIcon className="h-6 w-6" style={{ color: "var(--fictil-ink-muted)" }} />
          <p className="mt-2 text-xs font-semibold">{t("timeline.emptyTitle")}</p>
          <p className="mt-1 text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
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
                borderColor: "var(--fictil-border)",
                backgroundColor: "var(--fictil-surface)",
              }}
            >
              <div className="flex flex-wrap items-center justify-between gap-1.5">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span
                    className="font-mono-tech rounded-md px-1.5 py-0.5 text-[11px] font-semibold"
                    style={{
                      backgroundColor: "var(--fictil-surface-muted)",
                      color: "var(--fictil-ink)",
                    }}
                  >
                    {snap.shortRev}
                  </span>
                  {snap.tags.map((tag) => (
                    <span
                      key={tag}
                      className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-accent-soft)",
                        color: "var(--fictil-accent)",
                      }}
                    >
                      {tag}
                    </span>
                  ))}
                  {snap.hasDataBackup && (
                    <span
                      className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-sage-soft)",
                        color: "var(--fictil-sage)",
                      }}
                    >
                      <ShieldKeyIcon className="h-2.5 w-2.5" />
                      <span>{t("timeline.dataBackupBadge")}</span>
                    </span>
                  )}
                </div>
                <time
                  className="text-[10px]"
                  style={{ color: "var(--fictil-ink-muted)" }}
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
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface-muted)",
                    color: "var(--fictil-ink)",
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

      {/* Rollback Confirmation Stage Dialog */}
      <StageOverlay
        open={Boolean(target)}
        variant="dialog"
        canDismiss={!rollingBack}
        lightDismiss
        labelledBy={titleId}
        initialFocusRef={titleRef}
        onClose={closeConfirm}
        panelStyle={{ maxWidth: "min(440px, 100%)" }}
      >
        <div
          className="flex shrink-0 items-start justify-between gap-3 border-b px-5 py-4"
          style={{ borderColor: "var(--fictil-border)" }}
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
            onClick={closeConfirm}
            className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border)",
              backgroundColor: "var(--fictil-surface-muted)",
            }}
          >
            <CloseIcon className="h-3.5 w-3.5" />
          </button>
        </div>

        <div className="fictil-scroll min-h-0 flex-1 space-y-3.5 overflow-y-auto px-5 py-4">
          {target && (
            <>
              <p className="text-xs leading-relaxed" style={{ color: "var(--fictil-ink)" }}>
                {t("timeline.dialog.body", {
                  rev: target.shortRev,
                  summary: target.summary,
                })}
              </p>

              <div
                className="rounded-xl border p-3"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface-muted)",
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
                    className="fictil-accent-check mt-0.5 h-4 w-4 shrink-0"
                  />
                  <span>{t("timeline.dialog.restoreDataLabel")}</span>
                </label>
                <p
                  id={restoreDescId}
                  className="mt-1.5 ps-6 text-[11px] leading-relaxed"
                  style={{ color: "var(--fictil-ink-muted)" }}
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
                style={{ color: "var(--fictil-danger)" }}
              >
                <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                <span className="break-words">{dialogError}</span>
              </p>
            )}
          </div>
        </div>

        <div
          className="flex shrink-0 items-center justify-end gap-2 border-t px-5 py-3"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface-muted)",
          }}
        >
          <button
            type="button"
            disabled={rollingBack}
            onClick={closeConfirm}
            className="min-h-9 rounded-xl border px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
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
              backgroundColor: "var(--fictil-accent)",
              color: "var(--fictil-accent-ink)",
            }}
          >
            {rollingBack ? t("timeline.dialog.rollingBack") : t("timeline.dialog.confirm")}
          </button>
        </div>
      </StageOverlay>
    </div>
  );
}
