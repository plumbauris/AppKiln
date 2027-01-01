import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  CloseIcon,
  RefreshIcon,
  TrashIcon,
} from "./Icons";
import { StageOverlay } from "./StageOverlay";
import {
  extractErrorMessage,
  formatBytes,
  uninstallApp,
} from "../lib/fictilApi";
import type { AppRecord, UninstallAppResult } from "../lib/fictilApi";

const CLEANUP_GUARANTEES = [
  "processes",
  "shortcuts",
  "secrets",
  "sandbox",
] as const;

interface UninstallAppDialogProps {
  open: boolean;
  app: AppRecord | null;
  appSizeBytes?: number | null;
  onClose: () => void;
  onUninstalled: (result: UninstallAppResult) => void;
}

export function UninstallAppDialog({
  open,
  app,
  appSizeBytes,
  onClose,
  onUninstalled,
}: UninstallAppDialogProps) {
  const { t } = useTranslation();

  const cancelBtnRef = useRef<HTMLButtonElement | null>(null);
  const doneBtnRef = useRef<HTMLButtonElement | null>(null);
  const mountedRef = useRef(true);
  const appRef = useRef<AppRecord | null>(app);
  const activeAppIdRef = useRef<string | null>(app?.id ?? null);
  const requestSeqRef = useRef(0);
  const onUninstalledRef = useRef(onUninstalled);

  appRef.current = app;
  onUninstalledRef.current = onUninstalled;
  const appId = app?.id ?? null;

  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<UninstallAppResult | null>(null);

  const titleId = useId();
  const descId = useId();

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (open && result !== null) {
      doneBtnRef.current?.focus({ preventScroll: true });
    }
  }, [open, result]);

  useEffect(() => {
    const currentApp = appRef.current;
    if (open && currentApp) {
      activeAppIdRef.current = currentApp.id;
      requestSeqRef.current += 1;
      setBusy(false);
      setError(null);
      setResult(null);
    } else {
      activeAppIdRef.current = null;
      requestSeqRef.current += 1;
    }
  }, [open, appId]);

  async function handleConfirm() {
    if (!app || busy) return;

    const reqAppId = app.id;
    const seq = ++requestSeqRef.current;
    const isStale = () =>
      !mountedRef.current ||
      activeAppIdRef.current !== reqAppId ||
      requestSeqRef.current !== seq;

    setBusy(true);
    setError(null);
    try {
      const res = await uninstallApp(reqAppId);
      if (isStale()) return;
      setResult(res);
      onUninstalledRef.current(res);
    } catch (err) {
      if (isStale()) return;
      setError(extractErrorMessage(err));
    } finally {
      if (!isStale()) {
        setBusy(false);
      }
    }
  }

  return (
    <StageOverlay
      open={open && Boolean(app)}
      variant="dialog"
      canDismiss={!busy}
      lightDismiss
      labelledBy={titleId}
      describedBy={descId}
      initialFocusRef={cancelBtnRef}
      onClose={onClose}
      panelStyle={{ maxWidth: "min(500px, 100%)" }}
    >
      <div
        className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
        style={{ borderColor: "var(--fictil-border)" }}
      >
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            {result ? (
              <CheckIcon className="h-4.5 w-4.5 shrink-0" style={{ color: "var(--fictil-sage)" }} />
            ) : (
              <TrashIcon className="h-4.5 w-4.5 shrink-0" style={{ color: "var(--fictil-danger)" }} />
            )}
            <h1 id={titleId} className="truncate text-lg font-bold tracking-tight">
              {result ? t("uninstall.doneTitle") : t("uninstall.title")}
            </h1>
          </div>
          {app && (
            <p
              className="font-mono-tech mt-0.5 truncate text-xs"
              style={{ color: "var(--fictil-ink-muted)" }}
            >
              {app.name} ({app.id})
            </p>
          )}
        </div>
        <button
          type="button"
          disabled={busy}
          aria-label={t("common.close")}
          onClick={onClose}
          className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition disabled:opacity-60"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface-muted)",
          }}
        >
          <CloseIcon className="h-4 w-4" />
        </button>
      </div>

      <div id={descId} className="fictil-scroll min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-5 sm:px-6">
        {result ? (
          <section
            role="status"
            className="space-y-2.5 rounded-2xl border p-4 text-xs"
            style={{
              borderColor: "var(--fictil-sage)",
              backgroundColor: "var(--fictil-sage-soft)",
            }}
          >
            <div
              className="flex items-center gap-2 text-sm font-semibold"
              style={{ color: "var(--fictil-sage)" }}
            >
              <CheckIcon className="h-4 w-4 shrink-0" />
              <span>
                {t("uninstall.reclaimedBanner", {
                  size: formatBytes(result.reclaimed_bytes),
                })}
              </span>
            </div>
            <p style={{ color: "var(--fictil-ink)" }}>
              {t("uninstall.doneBody", {
                appId: result.app_id,
                shortcuts: result.removed_shortcuts.length,
              })}
            </p>
          </section>
        ) : (
          <>
            <p className="text-sm leading-relaxed" style={{ color: "var(--fictil-ink)" }}>
              {t("uninstall.confirmText", {
                name: app?.name ?? "",
              })}
            </p>

            {typeof appSizeBytes === "number" && appSizeBytes > 0 && (
              <p
                className="font-mono-tech inline-flex items-center gap-1.5 rounded-full px-3 py-1 text-xs font-semibold"
                style={{
                  backgroundColor: "var(--fictil-surface-muted)",
                  color: "var(--fictil-ink-muted)",
                }}
              >
                <span>{t("uninstall.estimatedSizeLabel")}:</span>
                <span style={{ color: "var(--fictil-ink)" }}>
                  {formatBytes(appSizeBytes)}
                </span>
              </p>
            )}

            <section
              className="rounded-2xl border p-4"
              style={{
                borderColor: "var(--fictil-danger)",
                backgroundColor: "var(--fictil-danger-soft)",
              }}
            >
              <h2
                className="text-xs font-semibold uppercase tracking-wide"
                style={{ color: "var(--fictil-danger)" }}
              >
                {t("uninstall.guaranteesTitle")}
              </h2>
              <ul className="mt-2.5 space-y-2 text-xs leading-relaxed">
                {CLEANUP_GUARANTEES.map((key) => (
                  <li key={key} className="flex items-start gap-2">
                    <CheckIcon
                      className="mt-0.5 h-3.5 w-3.5 shrink-0"
                      style={{ color: "var(--fictil-danger)" }}
                    />
                    <span>{t(`uninstall.guarantees.${key}`)}</span>
                  </li>
                ))}
              </ul>
            </section>

            <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("uninstall.irreversibleHint")}
            </p>
          </>
        )}

        <div className="min-h-5">
          {error && (
            <p
              role="alert"
              className="flex items-start gap-1.5 text-xs font-medium"
              style={{ color: "var(--fictil-danger)" }}
            >
              <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span className="break-words">{error}</span>
            </p>
          )}
        </div>
      </div>

      <div
        className="flex shrink-0 items-center justify-end gap-2.5 border-t px-5 py-3.5 sm:px-6"
        style={{
          borderColor: "var(--fictil-border)",
          backgroundColor: "var(--fictil-surface-muted)",
        }}
      >
        {result ? (
          <button
            ref={doneBtnRef}
            type="button"
            onClick={onClose}
            className="min-h-10 rounded-xl px-5 py-2 text-sm font-semibold transition"
            style={{
              backgroundColor: "var(--fictil-accent)",
              color: "var(--fictil-accent-ink)",
            }}
          >
            {t("common.done")}
          </button>
        ) : (
          <>
            <button
              ref={cancelBtnRef}
              type="button"
              disabled={busy}
              onClick={onClose}
              className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
              style={{
                borderColor: "var(--fictil-border-strong)",
                backgroundColor: "var(--fictil-surface)",
              }}
            >
              {t("common.cancel")}
            </button>
            <button
              type="button"
              disabled={busy || !app}
              onClick={() => void handleConfirm()}
              className="inline-flex min-h-10 items-center gap-2 rounded-xl px-5 py-2 text-sm font-semibold transition disabled:opacity-60"
              style={{
                backgroundColor: "var(--fictil-danger)",
                color: "var(--fictil-danger-ink)",
              }}
            >
              {busy ? (
                <RefreshIcon className="h-4 w-4 animate-spin" />
              ) : (
                <TrashIcon className="h-4 w-4" />
              )}
              <span>
                {busy ? t("uninstall.uninstalling") : t("uninstall.confirm")}
              </span>
            </button>
          </>
        )}
      </div>
    </StageOverlay>
  );
}
