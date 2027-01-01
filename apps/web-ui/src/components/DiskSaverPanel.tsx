import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  HardDriveIcon,
  RefreshIcon,
  TrashIcon,
} from "./Icons";
import {
  computeStorageCategoryBytes,
  extractErrorMessage,
  formatBytes,
  runDiskSaver,
} from "../lib/fictilApi";
import type { DiskSaverReport, StorageBreakdown } from "../lib/fictilApi";

interface DiskSaverPanelProps {
  usage: StorageBreakdown | null;
  loading: boolean;
  error: string | null;
  onRefresh: () => void;
  onCleaned: (report: DiskSaverReport) => void;
}

const STORAGE_CATEGORIES = [
  { key: "pnpm_store_bytes", color: "var(--fictil-accent)" },
  { key: "uv_cache_bytes", color: "var(--fictil-amber)" },
  { key: "uv_python_bytes", color: "var(--fictil-sage)" },
  { key: "runtimes_bytes", color: "var(--fictil-border-strong)" },
  { key: "sandboxes_total_bytes", color: "color-mix(in oklab, var(--fictil-accent) 65%, var(--fictil-ink))" },
  { key: "temp_bytes", color: "var(--fictil-danger)" },
] as const;

export function DiskSaverPanel({
  usage,
  loading,
  error,
  onRefresh,
  onCleaned,
}: DiskSaverPanelProps) {
  const { t } = useTranslation();

  const mountedRef = useRef(true);
  const cleanSeqRef = useRef(0);
  const onCleanedRef = useRef(onCleaned);
  onCleanedRef.current = onCleaned;

  const [cleaning, setCleaning] = useState(false);
  const [cleanError, setCleanError] = useState<string | null>(null);
  const [report, setReport] = useState<DiskSaverReport | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  async function handleRunDiskSaver() {
    if (cleaning) return;
    const seq = ++cleanSeqRef.current;
    setCleaning(true);
    setCleanError(null);
    setReport(null);
    try {
      const res = await runDiskSaver();
      if (!mountedRef.current || cleanSeqRef.current !== seq) return;
      setReport(res);
      onCleanedRef.current(res);
    } catch (err) {
      if (!mountedRef.current || cleanSeqRef.current !== seq) return;
      setCleanError(extractErrorMessage(err));
    } finally {
      if (mountedRef.current && cleanSeqRef.current === seq) {
        setCleaning(false);
      }
    }
  }

  const totalBytes = usage?.total_bytes ?? 0;
  const categoryBytes = usage ? computeStorageCategoryBytes(usage) : null;

  return (
    <section
      className="space-y-4 rounded-2xl border p-4 sm:p-5"
      style={{
        borderColor: "var(--fictil-border)",
        backgroundColor: "var(--fictil-bg)",
      }}
      aria-labelledby="disk-saver-heading"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <HardDriveIcon className="h-4 w-4 shrink-0" style={{ color: "var(--fictil-accent)" }} />
            <h3 id="disk-saver-heading" className="text-sm font-semibold">
              {t("diskSaver.title")}
            </h3>
            {usage && (
              <span
                className="font-mono-tech rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                style={{
                  backgroundColor: "var(--fictil-surface-muted)",
                  color: "var(--fictil-ink)",
                }}
              >
                {t("diskSaver.totalBadge", { size: formatBytes(usage.total_bytes) })}
              </span>
            )}
          </div>
          <p className="mt-1 text-xs leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("diskSaver.subtitle")}
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            disabled={loading || cleaning}
            onClick={onRefresh}
            className="inline-flex min-h-9 items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
            }}
          >
            <RefreshIcon className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`} />
            <span>{loading ? t("common.refreshing") : t("diskSaver.refresh")}</span>
          </button>

          <button
            type="button"
            disabled={cleaning || loading}
            onClick={() => void handleRunDiskSaver()}
            className="inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
            style={{
              backgroundColor: "var(--fictil-accent)",
              color: "var(--fictil-accent-ink)",
            }}
          >
            {cleaning ? (
              <RefreshIcon className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <TrashIcon className="h-3.5 w-3.5" />
            )}
            <span>{cleaning ? t("diskSaver.cleaning") : t("diskSaver.runCta")}</span>
          </button>
        </div>
      </div>

      {/* Inline error row with reserved space */}
      <div className="min-h-5">
        {(error || cleanError) && (
          <p
            role="alert"
            className="flex items-start gap-1.5 text-xs font-medium"
            style={{ color: "var(--fictil-danger)" }}
          >
            <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            <span className="break-words">{cleanError ?? error}</span>
          </p>
        )}
      </div>

      {/* Cleanup completion report */}
      {report && (
        <div
          role="status"
          className="space-y-2 rounded-xl border p-3.5 text-xs"
          style={{
            borderColor: "var(--fictil-sage)",
            backgroundColor: "var(--fictil-sage-soft)",
          }}
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-1.5 font-semibold" style={{ color: "var(--fictil-sage)" }}>
              <CheckIcon className="h-4 w-4 shrink-0" />
              <span>
                {t("diskSaver.report.reclaimedTitle", {
                  size: formatBytes(report.reclaimed_bytes),
                })}
              </span>
            </div>
            <span className="font-mono-tech text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
              {formatBytes(report.before_bytes)} → {formatBytes(report.after_bytes)}
            </span>
          </div>

          <div className="flex flex-wrap items-center gap-1.5">
            <span
              className="rounded-full px-2 py-0.5 text-[11px] font-medium"
              style={{
                backgroundColor: "var(--fictil-surface)",
                color: report.pnpm_pruned ? "var(--fictil-sage)" : "var(--fictil-ink-muted)",
              }}
            >
              {report.pnpm_pruned
                ? t("diskSaver.report.pnpmPruned")
                : t("diskSaver.report.pnpmSkipped")}
            </span>
            <span
              className="rounded-full px-2 py-0.5 text-[11px] font-medium"
              style={{
                backgroundColor: "var(--fictil-surface)",
                color: report.uv_pruned ? "var(--fictil-sage)" : "var(--fictil-ink-muted)",
              }}
            >
              {report.uv_pruned
                ? t("diskSaver.report.uvPruned")
                : t("diskSaver.report.uvSkipped")}
            </span>
            <span
              className="font-mono-tech rounded-full px-2 py-0.5 text-[11px] font-medium"
              style={{
                backgroundColor: "var(--fictil-surface)",
                color: "var(--fictil-ink-muted)",
              }}
            >
              {t("diskSaver.report.tempCleaned", {
                size: formatBytes(report.temp_cleaned_bytes),
              })}
            </span>
          </div>

          {report.warnings.length > 0 && (
            <div
              className="space-y-1 rounded-lg border px-3 py-2 text-[11px]"
              style={{
                borderColor: "var(--fictil-amber)",
                backgroundColor: "var(--fictil-amber-soft)",
                color: "var(--fictil-ink)",
              }}
            >
              <p className="font-semibold" style={{ color: "var(--fictil-amber)" }}>
                {t("diskSaver.report.warningsTitle")}
              </p>
              <ul className="list-disc space-y-0.5 ps-4">
                {report.warnings.map((warning, idx) => (
                  <li key={idx} className="break-words">
                    {warning}
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
      )}

      {/* Breakdown bars + grid */}
      {loading && !usage ? (
        <div
          className="flex items-center gap-2 rounded-xl border px-4 py-6 text-xs"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface)",
            color: "var(--fictil-ink-muted)",
          }}
        >
          <RefreshIcon className="h-3.5 w-3.5 animate-spin" style={{ color: "var(--fictil-accent)" }} />
          <span>{t("diskSaver.loading")}</span>
        </div>
      ) : usage && categoryBytes ? (
        <div className="space-y-3">
          {totalBytes > 0 && (
            <div
              className="flex h-2.5 w-full overflow-hidden rounded-full"
              style={{ backgroundColor: "var(--fictil-surface-muted)" }}
              aria-hidden="true"
            >
              {STORAGE_CATEGORIES.map((cat) => {
                const value = categoryBytes[cat.key];
                if (value <= 0) return null;
                const pct = Math.min(100, (value / totalBytes) * 100);
                return (
                  <div
                    key={cat.key}
                    style={{
                      width: `${pct}%`,
                      minWidth: "3px",
                      backgroundColor: cat.color,
                    }}
                  />
                );
              })}
            </div>
          )}

          <dl className="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
            {STORAGE_CATEGORIES.map((cat) => {
              const value = categoryBytes[cat.key];
              const pct =
                totalBytes > 0 ? Math.round((value / totalBytes) * 100) : 0;
              return (
                <div
                  key={cat.key}
                  className="flex items-center justify-between gap-2 rounded-xl border px-3 py-2.5 text-xs"
                  style={{
                    borderColor: "var(--fictil-border)",
                    backgroundColor: "var(--fictil-surface)",
                  }}
                >
                  <dt className="flex min-w-0 items-center gap-2">
                    <span
                      className="h-2.5 w-2.5 shrink-0 rounded-full"
                      style={{ backgroundColor: cat.color }}
                      aria-hidden="true"
                    />
                    <span className="truncate" style={{ color: "var(--fictil-ink-muted)" }}>
                      {t(`diskSaver.categories.${cat.key}`)}
                    </span>
                  </dt>
                  <dd className="font-mono-tech shrink-0 font-semibold">
                    {formatBytes(value)}
                    {totalBytes > 0 && value > 0 && (
                      <span
                        className="ms-1 text-[10px] font-normal"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {pct}%
                      </span>
                    )}
                  </dd>
                </div>
              );
            })}
          </dl>
        </div>
      ) : (
        <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
          {t("diskSaver.empty")}
        </p>
      )}
    </section>
  );
}
