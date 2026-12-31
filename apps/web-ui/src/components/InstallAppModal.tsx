import { useEffect, useId, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  CloseIcon,
  PackageIcon,
  RefreshIcon,
  ShortcutIcon,
} from "./Icons";
import {
  bindDialogLightDismiss,
  detectShortcutPresence,
  extractErrorMessage,
  installApp,
  updateAppShortcuts,
} from "../lib/kilnApi";
import type {
  AppRecord,
  InstallAppResult,
  UpdateShortcutsResult,
} from "../lib/kilnApi";

interface InstallAppModalProps {
  open: boolean;
  app: AppRecord | null;
  mode: "install" | "shortcuts";
  onClose: () => void;
  onInstalled: (result: InstallAppResult) => void;
  onShortcutsUpdated: (result: UpdateShortcutsResult) => void;
}

export function InstallAppModal({
  open,
  app,
  mode,
  onClose,
  onInstalled,
  onShortcutsUpdated,
}: InstallAppModalProps) {
  const { t } = useTranslation();

  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const doneBtnRef = useRef<HTMLButtonElement | null>(null);
  const mountedRef = useRef(true);
  const appRef = useRef<AppRecord | null>(app);
  const activeAppIdRef = useRef<string | null>(app?.id ?? null);
  const requestSeqRef = useRef(0);
  const busyRef = useRef(false);
  const openRef = useRef(open);
  const onCloseRef = useRef(onClose);
  const onInstalledRef = useRef(onInstalled);
  const onShortcutsUpdatedRef = useRef(onShortcutsUpdated);

  appRef.current = app;
  openRef.current = open;
  onCloseRef.current = onClose;
  onInstalledRef.current = onInstalled;
  onShortcutsUpdatedRef.current = onShortcutsUpdated;
  const appId = app?.id ?? null;

  const [createDesktop, setCreateDesktop] = useState(true);
  const [createStartMenu, setCreateStartMenu] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [installResult, setInstallResult] = useState<InstallAppResult | null>(null);
  const [shortcutsResult, setShortcutsResult] =
    useState<UpdateShortcutsResult | null>(null);
  const hasResult = Boolean(installResult || shortcutsResult);

  const titleId = useId();
  const desktopCheckId = useId();
  const startMenuCheckId = useId();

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
    if (open && hasResult) {
      doneBtnRef.current?.focus({ preventScroll: true });
    }
  }, [open, hasResult]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    const currentApp = appRef.current;
    if (open && currentApp) {
      activeAppIdRef.current = currentApp.id;
      requestSeqRef.current += 1;
      setBusy(false);
      setError(null);
      setInstallResult(null);
      setShortcutsResult(null);
      if (mode === "shortcuts") {
        const presence = detectShortcutPresence(currentApp.shortcutPaths);
        setCreateDesktop(presence.hasDesktop);
        setCreateStartMenu(presence.hasStartMenu);
      } else {
        setCreateDesktop(true);
        setCreateStartMenu(true);
      }
      if (!dialog.open) {
        dialog.showModal();
        titleRef.current?.focus({ preventScroll: true });
      }
    } else {
      activeAppIdRef.current = null;
      requestSeqRef.current += 1;
      if (dialog.open) {
        dialog.close();
      }
    }
  }, [open, appId, mode]);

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

  const isInstallMode = mode === "install";

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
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
      if (isInstallMode) {
        const res = await installApp(reqAppId, {
          createDesktopShortcut: createDesktop,
          createStartMenuShortcut: createStartMenu,
        });
        if (isStale()) return;
        setInstallResult(res);
        onInstalledRef.current(res);
      } else {
        const res = await updateAppShortcuts(
          reqAppId,
          createDesktop,
          createStartMenu,
        );
        if (isStale()) return;
        setShortcutsResult(res);
        onShortcutsUpdatedRef.current(res);
      }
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
      className="kiln-dialog"
      style={{ maxWidth: "min(520px, calc(100vw - 1.5rem))" }}
      {...({ closedby: busy ? "none" : "any" } as Record<string, string>)}
    >
      <div
        className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
        style={{ borderColor: "var(--kiln-border)" }}
      >
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            {isInstallMode ? (
              <PackageIcon className="h-4.5 w-4.5 shrink-0" style={{ color: "var(--kiln-accent)" }} />
            ) : (
              <ShortcutIcon className="h-4.5 w-4.5 shrink-0" style={{ color: "var(--kiln-accent)" }} />
            )}
            <h1
              ref={titleRef}
              id={titleId}
              tabIndex={-1}
              className="truncate text-lg font-bold tracking-tight"
            >
              {isInstallMode ? t("install.title") : t("install.shortcutsTitle")}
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

      <form onSubmit={handleSubmit} className="flex min-h-0 flex-1 flex-col">
        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-5 sm:px-6">
          {installResult ? (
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
                <span>{t("install.success.title", { tag: installResult.installed_tag })}</span>
              </div>
              <dl className="grid gap-2 sm:grid-cols-2">
                <div>
                  <dt style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("install.success.tagLabel")}
                  </dt>
                  <dd className="font-mono-tech mt-0.5 font-semibold">
                    {installResult.installed_tag}
                    {installResult.tag_created
                      ? ` · ${t("install.success.tagCreated")}`
                      : ` · ${t("install.success.tagReused")}`}
                  </dd>
                </div>
                <div>
                  <dt style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("install.success.iconLabel")}
                  </dt>
                  <dd className="mt-0.5 font-semibold">
                    {t(`install.iconSource.${installResult.icon_source}`)}
                  </dd>
                </div>
                <div>
                  <dt style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("install.success.shortcutsLabel")}
                  </dt>
                  <dd className="font-mono-tech mt-0.5 font-semibold">
                    {t("install.success.shortcutsCount", {
                      count: installResult.shortcut_paths.length,
                    })}
                  </dd>
                </div>
                <div>
                  <dt style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("install.success.buildLabel")}
                  </dt>
                  <dd className="mt-0.5 font-semibold">
                    {installResult.static_built
                      ? t("install.success.staticBuiltYes")
                      : t("install.success.staticBuiltNo")}
                  </dd>
                </div>
              </dl>
              {installResult.shortcut_paths.length > 0 && (
                <ul
                  className="font-mono-tech space-y-1 rounded-xl border p-2.5 text-[11px]"
                  style={{
                    borderColor: "var(--kiln-border)",
                    backgroundColor: "var(--kiln-surface)",
                    color: "var(--kiln-ink-muted)",
                  }}
                >
                  {installResult.shortcut_paths.map((shortcut) => (
                    <li key={shortcut} className="break-all">
                      {shortcut}
                    </li>
                  ))}
                </ul>
              )}
            </section>
          ) : shortcutsResult ? (
            <section
              role="status"
              className="space-y-2 rounded-2xl border p-4 text-xs"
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
                <span>{t("install.shortcutsUpdated.title")}</span>
              </div>
              <p style={{ color: "var(--kiln-ink)" }}>
                {t("install.shortcutsUpdated.summary", {
                  active: shortcutsResult.shortcut_paths.length,
                  removed: shortcutsResult.removed_shortcuts.length,
                })}
              </p>
            </section>
          ) : (
            <>
              <p
                className="rounded-xl px-3.5 py-2.5 text-xs leading-relaxed"
                style={{
                  backgroundColor: "var(--kiln-surface-muted)",
                  color: "var(--kiln-ink-muted)",
                }}
              >
                {isInstallMode
                  ? app?.kind === "web"
                    ? t("install.webNotice")
                    : t("install.nativeNotice")
                  : t("install.shortcutsSubtitle")}
              </p>

              <fieldset className="space-y-2.5 border-0 p-0">
                <legend className="mb-2 text-xs font-semibold uppercase tracking-wide" style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("install.shortcutsLegend")}
                </legend>

                <label
                  htmlFor={desktopCheckId}
                  className="flex cursor-pointer items-start gap-3 rounded-xl border p-3.5 transition"
                  style={{
                    borderColor: createDesktop
                      ? "var(--kiln-accent)"
                      : "var(--kiln-border)",
                    backgroundColor: createDesktop
                      ? "var(--kiln-accent-soft)"
                      : "var(--kiln-surface)",
                  }}
                >
                  <input
                    id={desktopCheckId}
                    type="checkbox"
                    checked={createDesktop}
                    disabled={busy}
                    onChange={(e) => setCreateDesktop(e.target.checked)}
                    className="kiln-accent-check mt-0.5 h-4 w-4 shrink-0"
                  />
                  <span>
                    <span className="block text-sm font-semibold">
                      {t("install.desktopLabel")}
                    </span>
                    <span
                      className="mt-0.5 block text-xs leading-relaxed"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {t("install.desktopHint")}
                    </span>
                  </span>
                </label>

                <label
                  htmlFor={startMenuCheckId}
                  className="flex cursor-pointer items-start gap-3 rounded-xl border p-3.5 transition"
                  style={{
                    borderColor: createStartMenu
                      ? "var(--kiln-accent)"
                      : "var(--kiln-border)",
                    backgroundColor: createStartMenu
                      ? "var(--kiln-accent-soft)"
                      : "var(--kiln-surface)",
                  }}
                >
                  <input
                    id={startMenuCheckId}
                    type="checkbox"
                    checked={createStartMenu}
                    disabled={busy}
                    onChange={(e) => setCreateStartMenu(e.target.checked)}
                    className="kiln-accent-check mt-0.5 h-4 w-4 shrink-0"
                  />
                  <span>
                    <span className="block text-sm font-semibold">
                      {t("install.startMenuLabel")}
                    </span>
                    <span
                      className="mt-0.5 block text-xs leading-relaxed"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {t("install.startMenuHint")}
                    </span>
                  </span>
                </label>
              </fieldset>

              {!createDesktop && !createStartMenu && (
                <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                  {isInstallMode
                    ? t("install.noShortcutsHint")
                    : t("install.removeAllShortcutsHint")}
                </p>
              )}

              <p className="text-[11px] leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("install.perUserHint")}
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
          {hasResult ? (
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
                type="submit"
                disabled={busy || !app}
                className="inline-flex min-h-10 items-center gap-2 rounded-xl px-5 py-2 text-sm font-semibold transition disabled:opacity-60"
                style={{
                  backgroundColor: "var(--kiln-accent)",
                  color: "var(--kiln-accent-ink)",
                }}
              >
                {busy && <RefreshIcon className="h-4 w-4 animate-spin" />}
                <span>
                  {busy
                    ? isInstallMode
                      ? t("install.installing")
                      : t("install.updatingShortcuts")
                    : isInstallMode
                      ? t("install.submit")
                      : t("install.saveShortcuts")}
                </span>
              </button>
            </>
          )}
        </div>
      </form>
    </dialog>
  );
}
