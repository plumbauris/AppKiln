import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CloseIcon,
  KilnMark,
  LaunchIcon,
  PlayIcon,
  RefreshIcon,
  SparkIcon,
} from "./components/Icons";
import { applyDocumentLang, persistLocalePreference } from "./i18n";
import type { SupportedLocale } from "./i18n";
import {
  extractErrorMessage,
  getDaemonStatus,
  getSettings,
  isDesktopRuntime,
  launchApp,
  listApps,
  listRuntimeStatus,
  openCompanionWindow,
  parseCompanionParams,
  saveSettings,
} from "./lib/kilnApi";
import type {
  AppRecord,
  DaemonStatus,
  RuntimeStatus,
  Settings,
} from "./lib/kilnApi";
import { subscribeDesktopTheme } from "./lib/theme";
import { CompanionPanel } from "./pages/CompanionPanel";
import { OnboardingWizard } from "./pages/OnboardingWizard";
import { PillView } from "./pages/PillView";
import { StudioDashboard } from "./pages/StudioDashboard";

type AppRoute = "/studio" | "/companion" | "/pill";

function normalizeRoute(pathname: string): AppRoute {
  if (pathname === "/companion") {
    return "/companion";
  }
  if (pathname === "/pill") {
    return "/pill";
  }
  return "/studio";
}

export function App() {
  const { t, i18n } = useTranslation();
  const [route, setRoute] = useState<AppRoute>(() =>
    normalizeRoute(window.location.pathname),
  );
  const [search, setSearch] = useState<string>(() => window.location.search);

  const [status, setStatus] = useState<DaemonStatus | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [runtimes, setRuntimes] = useState<RuntimeStatus[]>([]);
  const [apps, setApps] = useState<AppRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [companionBusyAppId, setCompanionBusyAppId] = useState<string | null>(
    null,
  );
  const [companionActionError, setCompanionActionError] = useState<
    string | null
  >(null);
  const [windowMaximized, setWindowMaximized] = useState(false);

  const inDesktop = isDesktopRuntime();
  const currentLocale: SupportedLocale = i18n.language === "en" ? "en" : "zh-CN";
  const i18nRef = useRef(i18n);
  i18nRef.current = i18n;
  const mainScrollRef = useRef<HTMLElement | null>(null);

  const companionParams = parseCompanionParams(search);
  const isStandaloneCompanion =
    route === "/companion" && companionParams.standalone;
  const isPillRoute = route === "/pill";

  useEffect(() => subscribeDesktopTheme(), []);

  useEffect(() => {
    const target = normalizeRoute(window.location.pathname);
    if (window.location.pathname !== target) {
      window.history.replaceState(null, "", `${target}${window.location.search}`);
    }
    const handlePopState = () => {
      setRoute(normalizeRoute(window.location.pathname));
      setSearch(window.location.search);
    };
    window.addEventListener("popstate", handlePopState);
    return () => window.removeEventListener("popstate", handlePopState);
  }, []);

  const navigate = useCallback((next: AppRoute) => {
    if (window.location.pathname !== next || window.location.search) {
      window.history.pushState(null, "", next);
    }
    mainScrollRef.current?.scrollTo({ top: 0 });
    window.scrollTo({ top: 0 });
    setRoute(next);
    setSearch("");
  }, []);

  const refreshState = useCallback(
    async (isInitial: boolean) => {
      if (!inDesktop) {
        setLoading(false);
        return;
      }
      if (isInitial) setLoading(true);
      else setRefreshing(true);
      setLoadError(null);
      try {
        const nextStatus = await getDaemonStatus();
        setStatus(nextStatus);
        const nextSettings = await getSettings();
        setSettings(nextSettings);
        if (
          isInitial &&
          !window.localStorage.getItem("appkiln.lang") &&
          (nextSettings.language === "zh-CN" || nextSettings.language === "en")
        ) {
          applyDocumentLang(nextSettings.language);
          void i18nRef.current.changeLanguage(nextSettings.language);
        }

        if (nextStatus.kiln_root) {
          const [nextRuntimes, nextApps] = await Promise.all([
            listRuntimeStatus(),
            listApps().catch(() => [] as AppRecord[]),
          ]);
          setRuntimes(nextRuntimes);
          setApps(nextApps);
        } else {
          setRuntimes([]);
          setApps([]);
        }
      } catch (err) {
        setLoadError(extractErrorMessage(err));
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [inDesktop],
  );

  // Sync saved language preference for standalone Companion or Pill window without blocking render.
  useEffect(() => {
    if ((!isStandaloneCompanion && !isPillRoute) || !inDesktop) return;
    if (window.localStorage.getItem("appkiln.lang")) return;
    let active = true;
    void getSettings()
      .then((nextSettings) => {
        if (!active) return;
        if (nextSettings.language === "zh-CN" || nextSettings.language === "en") {
          applyDocumentLang(nextSettings.language);
          void i18nRef.current.changeLanguage(nextSettings.language);
        }
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [isStandaloneCompanion, isPillRoute, inDesktop]);

  // Keep language (and Studio settings) synchronized live across /studio, /companion, and /pill.
  useEffect(() => {
    if (!inDesktop) return;
    let active = true;
    let unlisten: (() => void) | null = null;
    void listen<Settings>("kiln://settings-updated", (event) => {
      if (!active || !event.payload) return;
      if (!isStandaloneCompanion && !isPillRoute) {
        setSettings(event.payload);
      }
      const nextLang = event.payload.language;
      const resolved: SupportedLocale =
        nextLang === "zh-CN" || nextLang === "en"
          ? nextLang
          : window.navigator.language.toLowerCase().startsWith("zh")
            ? "zh-CN"
            : "en";
      applyDocumentLang(resolved);
      void i18nRef.current.changeLanguage(resolved);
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
  }, [inDesktop, isStandaloneCompanion, isPillRoute]);

  useEffect(() => {
    if (!inDesktop || isStandaloneCompanion || isPillRoute) return;
    let active = true;
    let unlisten: (() => void) | null = null;
    const win = getCurrentWindow();
    const syncMaximized = () => {
      void win
        .isMaximized()
        .then((val) => {
          if (active) setWindowMaximized(val);
        })
        .catch(() => {});
    };
    syncMaximized();
    void win
      .onResized(() => {
        syncMaximized();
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
  }, [inDesktop, isStandaloneCompanion, isPillRoute]);

  useEffect(() => {
    if (isStandaloneCompanion || isPillRoute) return;
    void refreshState(true);
  }, [isStandaloneCompanion, isPillRoute, refreshState]);

  // Keep running-app list fresh whenever the user switches to the in-Studio /companion tab.
  useEffect(() => {
    if (route !== "/companion" || isStandaloneCompanion || !inDesktop || !status?.kiln_root) {
      return;
    }
    let active = true;
    void Promise.all([getDaemonStatus(), listApps()])
      .then(([nextStatus, nextApps]) => {
        if (!active) return;
        setStatus(nextStatus);
        setApps(nextApps);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [route, isStandaloneCompanion, inDesktop, status?.kiln_root]);

  async function handleLanguageSwitch(nextLang: SupportedLocale) {
    persistLocalePreference(nextLang);
    await i18n.changeLanguage(nextLang);
    if (inDesktop && status?.kiln_root) {
      try {
        const updated = await saveSettings({ language: nextLang });
        setSettings(updated);
      } catch {
        // UI language still switched locally even if daemon persistence fails transiently.
      }
    }
  }

  function handleWizardComplete(nextStatus: DaemonStatus, nextSettings: Settings) {
    setStatus(nextStatus);
    setSettings(nextSettings);
    window.scrollTo({ top: 0 });
    void refreshState(false);
  }

  async function handleOpenMagneticCompanion(appId: string) {
    setCompanionActionError(null);
    setCompanionBusyAppId(appId);
    try {
      await openCompanionWindow(appId);
    } catch (err) {
      setCompanionActionError(extractErrorMessage(err));
    } finally {
      setCompanionBusyAppId(null);
    }
  }

  async function handleLaunchAndCustomize(appId: string) {
    setCompanionActionError(null);
    setCompanionBusyAppId(appId);
    try {
      await launchApp(appId, true);
      const nextStatus = await getDaemonStatus();
      setStatus(nextStatus);
      await openCompanionWindow(appId);
    } catch (err) {
      setCompanionActionError(extractErrorMessage(err));
    } finally {
      setCompanionBusyAppId(null);
    }
  }

  // Transparent floating Kiln Pill route (no Studio header).
  if (isPillRoute) {
    return <PillView />;
  }

  // Borderless standalone magnetic Companion window (no Studio header).
  if (isStandaloneCompanion) {
    if (!companionParams.appId) {
      return (
        <main
          className="flex h-dvh w-full items-center justify-center p-5"
          style={{ backgroundColor: "var(--kiln-bg)" }}
        >
          <section className="kiln-card max-w-sm rounded-2xl p-6 text-center">
            <AlertIcon
              className="mx-auto h-7 w-7"
              style={{ color: "var(--kiln-amber)" }}
            />
            <h1 className="mt-3 text-base font-bold">
              {t("companion.missingAppTitle")}
            </h1>
            <p
              className="mt-1.5 text-xs leading-relaxed"
              style={{ color: "var(--kiln-ink-muted)" }}
            >
              {t("companion.missingAppBody")}
            </p>
          </section>
        </main>
      );
    }
    return <CompanionPanel appId={companionParams.appId} standalone />;
  }

  const runningSet = new Set(status?.running_apps ?? []);
  const runningApps = apps.filter((app) => runningSet.has(app.id));
  const stoppedApps = apps.filter(
    (app) => app.state !== "importing" && !runningSet.has(app.id),
  );

  return (
    <div className="flex h-dvh flex-col overflow-hidden">
      <header
        data-tauri-drag-region
        onDoubleClick={(e) => {
          if (!inDesktop) return;
          if ((e.target as HTMLElement | null)?.closest("button, a, input")) return;
          void getCurrentWindow().toggleMaximize();
        }}
        className="kiln-drag-strip relative z-50 shrink-0 border-b backdrop-blur-md"
        style={{
          backgroundColor:
            "color-mix(in oklab, var(--kiln-surface) 90%, transparent)",
          borderColor: "var(--kiln-border)",
        }}
      >
        <div
          data-tauri-drag-region
          className="flex w-full items-center justify-between gap-3 px-4 py-2.5 sm:px-5"
        >
          <div data-tauri-drag-region className="flex items-center gap-3">
            <KilnMark className="pointer-events-none h-8 w-8 shrink-0" />
            <div data-tauri-drag-region className="leading-tight">
              <div data-tauri-drag-region className="flex items-baseline gap-1.5">
                <span data-tauri-drag-region className="text-sm font-bold tracking-tight">
                  {t("brand.name")}
                </span>
                <span
                  data-tauri-drag-region
                  className="text-xs font-medium"
                  style={{ color: "var(--kiln-ink-muted)" }}
                >
                  · {t("brand.subtitle")}
                </span>
              </div>
              <p
                data-tauri-drag-region
                className="hidden text-[11px] sm:block"
                style={{ color: "var(--kiln-ink-muted)" }}
              >
                {t("brand.tagline")}
              </p>
            </div>
          </div>

          <div className="flex items-center gap-2 sm:gap-2.5">
            <nav
              aria-label="Primary"
              className="flex items-center gap-1 rounded-xl p-1"
              style={{ backgroundColor: "var(--kiln-surface-muted)" }}
            >
              {(["/studio", "/companion"] as const).map((item) => {
                const active = route === item;
                const label =
                  item === "/studio" ? t("nav.studio") : t("nav.companion");
                return (
                  <button
                    key={item}
                    type="button"
                    aria-current={active ? "page" : undefined}
                    onClick={() => navigate(item)}
                    className="rounded-lg px-3 py-1.5 text-xs font-semibold transition"
                    style={
                      active
                        ? {
                            backgroundColor: "var(--kiln-surface)",
                            color: "var(--kiln-ink)",
                            boxShadow: "0 1px 2px rgb(0 0 0 / 0.08)",
                          }
                        : {
                            color: "var(--kiln-ink-muted)",
                          }
                    }
                  >
                    {label}
                  </button>
                );
              })}
            </nav>

            <div
              role="group"
              aria-label={t("nav.switchLanguage")}
              className="flex items-center rounded-xl border p-0.5"
              style={{
                borderColor: "var(--kiln-border)",
                backgroundColor: "var(--kiln-surface-muted)",
              }}
            >
              {(
                [
                  { code: "zh-CN", label: t("nav.zhLabel") },
                  { code: "en", label: t("nav.enLabel") },
                ] as const
              ).map(({ code, label }) => {
                const active = currentLocale === code;
                return (
                  <button
                    key={code}
                    type="button"
                    aria-pressed={active}
                    onClick={() => void handleLanguageSwitch(code)}
                    className="rounded-lg px-2.5 py-1 text-xs font-semibold transition"
                    style={
                      active
                        ? {
                            backgroundColor: "var(--kiln-accent)",
                            color: "var(--kiln-accent-ink)",
                          }
                        : {
                            color: "var(--kiln-ink-muted)",
                          }
                    }
                  >
                    {label}
                  </button>
                );
              })}
            </div>

            {inDesktop && (
              <>
                <span
                  aria-hidden="true"
                  className="mx-0.5 h-5 w-px shrink-0"
                  style={{ backgroundColor: "var(--kiln-border)" }}
                />
                <div className="flex items-center gap-0.5">
                  <button
                    type="button"
                    title={t("nav.window.minimize")}
                    aria-label={t("nav.window.minimize")}
                    onClick={() => void getCurrentWindow().minimize()}
                    className="kiln-win-btn inline-flex h-8 w-8 items-center justify-center rounded-lg"
                  >
                    <svg
                      viewBox="0 0 16 16"
                      className="h-3.5 w-3.5"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.6"
                      strokeLinecap="round"
                      aria-hidden="true"
                    >
                      <path d="M3.5 8.5h9" />
                    </svg>
                  </button>
                  <button
                    type="button"
                    title={
                      windowMaximized
                        ? t("nav.window.restore")
                        : t("nav.window.maximize")
                    }
                    aria-label={
                      windowMaximized
                        ? t("nav.window.restore")
                        : t("nav.window.maximize")
                    }
                    onClick={() => void getCurrentWindow().toggleMaximize()}
                    className="kiln-win-btn inline-flex h-8 w-8 items-center justify-center rounded-lg"
                  >
                    {windowMaximized ? (
                      <svg
                        viewBox="0 0 16 16"
                        className="h-3.5 w-3.5"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="1.4"
                        aria-hidden="true"
                      >
                        <rect x="3.5" y="5.5" width="7" height="7" rx="1.2" />
                        <path d="M6 5.5V4.2c0-.4.3-.7.7-.7h5.1c.4 0 .7.3.7.7v5.1c0 .4-.3.7-.7.7H10.5" />
                      </svg>
                    ) : (
                      <svg
                        viewBox="0 0 16 16"
                        className="h-3.5 w-3.5"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="1.4"
                        aria-hidden="true"
                      >
                        <rect x="3.5" y="3.5" width="9" height="9" rx="1.4" />
                      </svg>
                    )}
                  </button>
                  <button
                    type="button"
                    title={t("nav.window.closeToTray")}
                    aria-label={t("nav.window.closeToTray")}
                    onClick={() => void getCurrentWindow().close()}
                    className="kiln-win-btn-close inline-flex h-8 w-8 items-center justify-center rounded-lg"
                  >
                    <CloseIcon className="h-3.5 w-3.5" />
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      </header>

      <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
        <main
          id="kiln-main-content"
          ref={mainScrollRef}
          className="kiln-scroll min-h-0 flex-1 overflow-y-auto"
        >
        {route === "/companion" ? (
          <div className="mx-auto max-w-3xl space-y-6 px-5 py-9">
            <section className="kiln-card rounded-2xl p-6 sm:p-8">
              <div className="flex flex-wrap items-start justify-between gap-4">
                <div className="flex items-start gap-3">
                  <div
                    className="flex h-11 w-11 shrink-0 items-center justify-center rounded-2xl"
                    style={{
                      backgroundColor: "var(--kiln-accent-soft)",
                      color: "var(--kiln-accent)",
                    }}
                  >
                    <SparkIcon className="h-5 w-5" />
                  </div>
                  <div>
                    <span
                      className="inline-block rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                      style={{
                        backgroundColor: "var(--kiln-accent-soft)",
                        color: "var(--kiln-accent)",
                      }}
                    >
                      {t("companion.badge")}
                    </span>
                    <h1 className="mt-1.5 text-2xl font-bold tracking-tight">
                      {t("companion.title")}
                    </h1>
                    <p
                      className="mt-1 text-sm"
                      style={{ color: "var(--kiln-ink-muted)" }}
                    >
                      {t("companion.subtitle")}
                    </p>
                  </div>
                </div>

                {inDesktop && (
                  <button
                    type="button"
                    disabled={refreshing}
                    onClick={() => void refreshState(false)}
                    className="inline-flex min-h-9 items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                    style={{
                      borderColor: "var(--kiln-border-strong)",
                      backgroundColor: "var(--kiln-surface)",
                    }}
                  >
                    <RefreshIcon
                      className={`h-3.5 w-3.5 ${refreshing ? "animate-spin" : ""}`}
                    />
                    <span>{t("common.refresh")}</span>
                  </button>
                )}
              </div>

              <p
                className="mt-4 text-sm leading-relaxed"
                style={{ color: "var(--kiln-ink-muted)" }}
              >
                {t("companion.description")}
              </p>

              <div className="mt-3 min-h-5">
                {companionActionError && (
                  <p
                    role="alert"
                    className="flex items-center gap-1.5 text-xs font-medium"
                    style={{ color: "var(--kiln-danger)" }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{companionActionError}</span>
                  </p>
                )}
              </div>

              {inDesktop && runningApps.length > 0 ? (
                <div className="mt-2 space-y-2.5">
                  <h2 className="text-sm font-semibold">
                    {t("companion.selector.runningTitle")}
                  </h2>
                  <ul className="space-y-2.5">
                    {runningApps.map((app) => {
                      const busy = companionBusyAppId === app.id;
                      return (
                        <li
                          key={app.id}
                          className="flex flex-wrap items-center justify-between gap-3 rounded-xl border p-3.5"
                          style={{
                            borderColor: "var(--kiln-border)",
                            backgroundColor: "var(--kiln-bg)",
                          }}
                        >
                          <div className="min-w-0">
                            <p className="truncate text-sm font-bold">{app.name}</p>
                            <p
                              className="font-mono-tech mt-0.5 text-[11px]"
                              style={{ color: "var(--kiln-ink-muted)" }}
                            >
                              {app.id} · {t(`apps.kind.${app.kind}`)}
                            </p>
                          </div>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleOpenMagneticCompanion(app.id)}
                            className="inline-flex min-h-9 shrink-0 items-center gap-1.5 rounded-xl px-3.5 py-2 text-xs font-semibold transition disabled:opacity-60"
                            style={{
                              backgroundColor: "var(--kiln-accent)",
                              color: "var(--kiln-accent-ink)",
                            }}
                          >
                            <LaunchIcon className="h-3.5 w-3.5" />
                            <span>
                              {busy
                                ? t("companion.selector.opening")
                                : t("companion.selector.openMagnetic")}
                            </span>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </div>
              ) : (
                <div
                  className="mt-2 rounded-xl border p-5 text-center"
                  style={{
                    borderColor: "var(--kiln-border)",
                    backgroundColor: "var(--kiln-surface-muted)",
                  }}
                >
                  <p className="text-sm font-semibold">
                    {t("companion.selector.runningEmptyTitle")}
                  </p>
                  <p
                    className="mx-auto mt-1 max-w-md text-xs leading-relaxed"
                    style={{ color: "var(--kiln-ink-muted)" }}
                  >
                    {t("companion.selector.runningEmptyBody")}
                  </p>
                  <button
                    type="button"
                    onClick={() => navigate("/studio")}
                    className="mt-4 inline-flex min-h-10 items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold"
                    style={{
                      backgroundColor: "var(--kiln-accent)",
                      color: "var(--kiln-accent-ink)",
                    }}
                  >
                    <span>{t("companion.selector.goToStudio")}</span>
                  </button>
                </div>
              )}

              {inDesktop && stoppedApps.length > 0 && (
                <div
                  className="mt-6 space-y-2.5 border-t pt-5"
                  style={{ borderColor: "var(--kiln-border)" }}
                >
                  <h2 className="text-xs font-semibold" style={{ color: "var(--kiln-ink-muted)" }}>
                    {t("companion.selector.stoppedTitle")}
                  </h2>
                  <ul className="grid gap-2 sm:grid-cols-2">
                    {stoppedApps.map((app) => {
                      const busy = companionBusyAppId === app.id;
                      return (
                        <li
                          key={app.id}
                          className="flex items-center justify-between gap-2 rounded-xl border px-3 py-2.5"
                          style={{
                            borderColor: "var(--kiln-border)",
                            backgroundColor: "var(--kiln-bg)",
                          }}
                        >
                          <span className="truncate text-xs font-semibold">
                            {app.name}
                          </span>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => void handleLaunchAndCustomize(app.id)}
                            className="inline-flex min-h-8 shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition disabled:opacity-60"
                            style={{
                              borderColor: "var(--kiln-border-strong)",
                              backgroundColor: "var(--kiln-surface)",
                            }}
                          >
                            <PlayIcon className="h-3 w-3" />
                            <span>{t("companion.selector.launchAndCustomize")}</span>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </div>
              )}

              <ul className="mt-6 grid gap-2 text-xs sm:grid-cols-3">
                {(["docked", "vision", "rollback"] as const).map((key) => (
                  <li
                    key={key}
                    className="flex items-start gap-2 rounded-xl px-3 py-2.5"
                    style={{ backgroundColor: "var(--kiln-surface-muted)" }}
                  >
                    <span
                      className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full"
                      style={{ backgroundColor: "var(--kiln-accent)" }}
                      aria-hidden="true"
                    />
                    <span>{t(`companion.features.${key}`)}</span>
                  </li>
                ))}
              </ul>
            </section>
          </div>
        ) : !inDesktop ? (
          <div className="mx-auto max-w-xl px-5 py-14">
            <section className="kiln-card rounded-2xl p-7 text-center">
              <AlertIcon
                className="mx-auto h-8 w-8"
                style={{ color: "var(--kiln-amber)" }}
              />
              <h1 className="mt-3 text-lg font-semibold">
                {t("common.browserPreviewTitle")}
              </h1>
              <p
                className="mt-2 text-sm leading-relaxed"
                style={{ color: "var(--kiln-ink-muted)" }}
              >
                {t("common.browserPreviewBody")}
              </p>
            </section>
          </div>
        ) : loading ? (
          <div className="flex min-h-[55vh] flex-col items-center justify-center gap-3 px-5">
            <RefreshIcon
              className="h-6 w-6 animate-spin"
              style={{ color: "var(--kiln-accent)" }}
            />
            <p className="text-sm" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("common.loading")}
            </p>
          </div>
        ) : loadError || !status || !settings ? (
          <div className="mx-auto max-w-xl px-5 py-14">
            <section
              role="alert"
              className="kiln-card rounded-2xl border p-6"
              style={{ borderColor: "var(--kiln-danger)" }}
            >
              <div className="flex items-start gap-3">
                <AlertIcon
                  className="mt-0.5 h-5 w-5 shrink-0"
                  style={{ color: "var(--kiln-danger)" }}
                />
                <div className="min-w-0 flex-1">
                  <h1 className="text-base font-semibold">
                    {t("common.errorPrefix")}
                  </h1>
                  <p
                    className="font-mono-tech mt-1 break-words text-xs"
                    style={{ color: "var(--kiln-ink-muted)" }}
                  >
                    {loadError ?? "Unknown daemon error"}
                  </p>
                  <button
                    type="button"
                    onClick={() => void refreshState(true)}
                    className="mt-4 inline-flex min-h-10 items-center rounded-xl px-4 py-2 text-sm font-semibold"
                    style={{
                      backgroundColor: "var(--kiln-accent)",
                      color: "var(--kiln-accent-ink)",
                    }}
                  >
                    {t("common.retry")}
                  </button>
                </div>
              </div>
            </section>
          </div>
        ) : !status.kiln_root ? (
          <OnboardingWizard
            language={currentLocale}
            onComplete={handleWizardComplete}
          />
        ) : (
          <StudioDashboard
            status={status}
            settings={settings}
            runtimes={runtimes}
            refreshing={refreshing}
            onRefresh={() => void refreshState(false)}
            onStatusChange={setStatus}
            onSettingsChange={setSettings}
          />
        )}
        </main>
        <div
          id="kiln-stage-overlay"
          className="pointer-events-none absolute inset-0 z-40 overflow-hidden"
        />
      </div>
    </div>
  );
}

export default App;
