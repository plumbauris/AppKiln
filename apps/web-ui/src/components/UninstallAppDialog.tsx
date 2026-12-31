import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  CloseIcon,
  RefreshIcon,
  TrashIcon,
} from "./Icons";
import {
  bindDialogLightDismiss,
  extractErrorMessage,
  formatBytes,
  uninstallApp,
} from "../lib/kilnApi";
import type { AppRecord, UninstallAppResult } from "../lib/kilnApi";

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

  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const cancelBtnRef = useRef<HTMLButtonElement | null>(null);
  const doneBtnRef = useRef<HTMLButtonElement | null>(null);
  const mountedRef = useRef(true);
  const appRef = useRef<AppRecord | null>(app);
  const activeAppIdRef = useRef<string | null>(app?.id ?? null);
  const requestSeqRef = useRef(0);
  const busyRef = useRef(false);
  const openRef = useRef(open);
  const onCloseRef = useRef(onClose);
  const onUninstalledRef = useRef(onUninstalled);

  appRef.current = app;
  openRef.current = open;
  onCloseRef.current = onClose;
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
    busyRef.current = busy;
  }, [busy]);

  useEffect(() => {
    if (open && result !== null) {
      doneBtnRef.current?.focus({ preventScroll: true });
    }
  }, [open, result]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    const currentApp = appRef.current;
    if (open && currentApp) {
      activeAppIdRef.current = currentApp.id;
      requestSeqRef.current += 1;
      setBusy(false);
      setError(null);
      setResult(null);
      if (!dialog.open) {
        dialog.showModal();
        // Focus the safe Cancel control by default in destructive confirmations.
        cancelBtnRef.current?.focus({ preventScroll: true });
      }
    } else {
      activeAppIdRef.current = null;
      requestSeqRef.current += 1;
      if (dialog.open) {
        dialog.close();
      }
    }
  }, [open, appId]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const onDialogClose = () => {
      dialog.returnValue = "";
      if (openRef.current) {
        onCloseRef.current();
      }
    };
    const onDialogCancel = (event: Event) => {
      if (busyRef.current) {
        event.preventDefault();
      }
    };
    dialog.addEventListener("close", onDialogClose);
    dialog.addEventListener("cancel", onDialogCancel);
    const cleanup = bindDialogLightDismiss(dialog, () => {
      if (!busyRef.current) {
        dialog.close();
      }
    });
    return () => {
      dialog.removeEventListener("close", onDialogClose);
      dialog.removeEventListener("cancel", onDialogCancel);
      cleanup?.();
    };
  }, []);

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
    <dialog
      ref={dialogRef}
      aria-labelledby={titleId}
      aria-describedby={descId}
      className="kiln-dialog"
      style={{ maxWidth: "min(500px, calc(100vw - 1.5rem))" }}
      {...({ closedby: busy ? "none" : "any" } as Record<string, string>)}
    >
      <div className="flex max-h-[calc(100dvh-2.5rem)] min-h-0 flex-1 flex-col">
        <div
          className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
          style={{ borderColor: "var(--kiln-border)" }}
        >
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            {result ? (
              <CheckIcon className="h-4.5 w-4.5 shrink-0" style={{ color: "var(--kiln-sage)" }} />
            ) : (
              <TrashIcon className="h-4.5 w-4.5 shrink-0" style={{ color: "var(--kiln-danger)" }} />
            )}
            <h1 id={titleId} className="truncate text-lg font-bold tracking-tight">
              {result ? t("uninstall.doneTitle") : t("uninstall.title")}
            </h1>
          </div>
          {app && (
            <p
              className="font-mono-tech mt-0.5 truncate text-xs"
              style={{ color: "var(--kiln-ink-muted)" }}
            >
              {app.name} ({app.id})
            </p>
          )}
        </div>
        <button
          type="button"
          disabled={busy}
          aria-label={t("common.close")}
          onClick={() => dialogRef.current?.close()}
          className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition disabled:opacity-60"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface-muted)",
          }}
        >
          <CloseIcon className="h-4 w-4" />
        </button>
      </div>

      <div id={descId} className="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-5 sm:px-6">
        {result ? (
          <section
            role="status"
            className="space-y-2.5 rounded-2xl border p-4 text-xs"
            style={{
              borderColor: "var(--kiln-sage)",
              backgroundColor: "var(--kiln-sage-soft)",
            }}
          >
            <div
              className="flex items-center gap-2 text-sm font-semibold"
              style={{ color: "var(--kiln-sage)" }}
            >
              <CheckIcon className="h-4 w-4 shrink-0" />
              <span>
                {t("uninstall.reclaimedBanner", {
                  size: formatBytes(result.reclaimed_bytes),
                })}
              </span>
            </div>
            <p style={{ color: "var(--kiln-ink)" }}>
              {t("uninstall.doneBody", {
                appId: result.app_id,
                shortcuts: result.removed_shortcuts.length,
              })}
            </p>
          </section>
        ) : (
          <>
            <p className="text-sm leading-relaxed" style={{ color: "var(--kiln-ink)" }}>
              {t("uninstall.confirmText", {
                name: app?.name ?? "",
              })}
            </p>

            {typeof appSizeBytes === "number" && appSizeBytes > 0 && (
              <p
                className="font-mono-tech inline-flex items-center gap-1.5 rounded-full px-3 py-1 text-xs font-semibold"
                style={{
                  backgroundColor: "var(--kiln-surface-muted)",
                  color: "var(--kiln-ink-muted)",
                }}
              >
                <span>{t("uninstall.estimatedSizeLabel")}:</span>
                <span style={{ color: "var(--kiln-ink)" }}>
                  {formatBytes(appSizeBytes)}
                </span>
              </p>
            )}

            <section
              className="rounded-2xl border p-4"
              style={{
                borderColor: "var(--kiln-danger)",
                backgroundColor: "var(--kiln-danger-soft)",
              }}
            >
              <h2
                className="text-xs font-semibold uppercase tracking-wide"
                style={{ color: "var(--kiln-danger)" }}
              >
                {t("uninstall.guaranteesTitle")}
              </h2>
              <ul className="mt-2.5 space-y-2 text-xs leading-relaxed">
                {CLEANUP_GUARANTEES.map((key) => (
                  <li key={key} className="flex items-start gap-2">
                    <CheckIcon
                      className="mt-0.5 h-3.5 w-3.5 shrink-0"
                      style={{ color: "var(--kiln-danger)" }}
                    />
                    <span>{t(`uninstall.guarantees.${key}`)}</span>
                  </li>
                ))}
              </ul>
            </section>

            <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("uninstall.irreversibleHint")}
            </p>
          </>
        )}

        <div className="min-h-5">
          {error && (
            <p
              role="alert"
              className="flex items-start gap-1.5 text-xs font-medium"
              style={{ color: "var(--kiln-danger)" }}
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
          borderColor: "var(--kiln-border)",
          backgroundColor: "var(--kiln-surface-muted)",
        }}
      >
        {result ? (
          <button
            ref={doneBtnRef}
            type="button"
            onClick={() => dialogRef.current?.close()}
            className="min-h-10 rounded-xl px-5 py-2 text-sm font-semibold transition"
            style={{
              backgroundColor: "var(--kiln-accent)",
              color: "var(--kiln-accent-ink)",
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
              onClick={() => dialogRef.current?.close()}
              className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
              style={{
                borderColor: "var(--kiln-border-strong)",
                backgroundColor: "var(--kiln-surface)",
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
                backgroundColor: "var(--kiln-danger)",
                color: "var(--kiln-danger-ink)",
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
      </div>
    </dialog>
  );
}
