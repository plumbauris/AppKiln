import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  ArrowLeftIcon,
  CloseIcon,
  FictilMark,
  RefreshIcon,
  SettingsIcon,
  SparkIcon,
} from "./components/Icons";
import { applyDocumentLang, persistLocalePreference } from "./i18n";
import type { SupportedLocale } from "./i18n";
import { hasConfiguredAiKey } from "./lib/homeView";
import type { SettingsSection } from "./lib/homeView";
import {
  extractErrorMessage,
  getDaemonStatus,
  getSettings,
  isDesktopRuntime,
  listRuntimeStatus,
  listSecretKeys,
  parseCompanionParams,
  saveSettings,
} from "./lib/fictilApi";
import type { DaemonStatus, RuntimeStatus, Settings } from "./lib/fictilApi";
import { stageOverlayStack } from "./lib/overlayStack";
import { shouldToggleStudioAssistantShortcut } from "./lib/studioAssistant";
import { subscribeDesktopTheme } from "./lib/theme";
import { CompanionPanel } from "./pages/CompanionPanel";
import { OnboardingWizard } from "./pages/OnboardingWizard";
import { PillView } from "./pages/PillView";
import { StudioDashboard } from "./pages/StudioDashboard";

type AppRoute = "/studio" | "/companion" | "/pill";

function normalizeRoute(pathname: string, search: string): AppRoute {
  if (pathname === "/pill") {
    return "/pill";
  }
  if (pathname === "/companion" && parseCompanionParams(search).standalone) {
    return "/companion";
  }
  return "/studio";
}

export function App() {
  const { t, i18n } = useTranslation();
  const [route, setRoute] = useState<AppRoute>(() =>
    normalizeRoute(window.location.pathname, window.location.search),
  );
  const [search, setSearch] = useState<string>(() => window.location.search);

  const [status, setStatus] = useState<DaemonStatus | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [runtimes, setRuntimes] = useState<RuntimeStatus[]>([]);
  const [configuredSecretKeys, setConfiguredSecretKeys] = useState<string[]>([]);
  const [studioView, setStudioView] = useState<"home" | "settings">("home");
  const [settingsSection, setSettingsSection] =
    useState<SettingsSection>("general");
  const [assistantOpen, setAssistantOpen] = useState(false);
  const [assistantStatusSummary, setAssistantStatusSummary] = useState<{
    running: boolean;
    pendingApproval: boolean;
  }>({ running: false, pendingApproval: false });
  const [hasActionableUpdate, setHasActionableUpdate] = useState(false);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [windowMaximized, setWindowMaximized] = useState(false);

  const inDesktop = isDesktopRuntime();
  const currentLocale: SupportedLocale = i18n.language === "en" ? "en" : "zh-CN";
  const i18nRef = useRef(i18n);
  i18nRef.current = i18n;
  const mainScrollRef = useRef<HTMLElement | null>(null);
  const secretKeysSeqRef = useRef(0);
  const mountedRef = useRef(true);

  const companionParams = parseCompanionParams(search);
  const isStandaloneCompanion =
    route === "/companion" && companionParams.standalone;
  const isPillRoute = route === "/pill";
  const fictilRoot = status?.fictil_root ?? null;
  const isConfigured = Boolean(
    inDesktop && !loading && !loadError && status && settings && fictilRoot,
  );
  const aiKeyConfigured = hasConfiguredAiKey(settings, configuredSecretKeys);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => subscribeDesktopTheme(), []);

  useEffect(() => {
    const syncLocation = () => {
      const nextRoute = normalizeRoute(
        window.location.pathname,
        window.location.search,
      );
      const nextSearch =
        nextRoute === "/companion" ? window.location.search : "";
      const expectedUrl = `${nextRoute}${nextSearch}`;
      const currentUrl = `${window.location.pathname}${window.location.search}`;
      if (currentUrl !== expectedUrl) {
        window.history.replaceState(null, "", expectedUrl);
      }
      setRoute(nextRoute);
      setSearch(nextSearch);
    };

    syncLocation();
    window.addEventListener("popstate", syncLocation);
    return () => window.removeEventListener("popstate", syncLocation);
  }, []);

  const handleSecretKeysChange = useCallback((keys: string[]) => {
    secretKeysSeqRef.current += 1;
    setConfiguredSecretKeys(keys);
  }, []);

  const handleOpenSettings = useCallback((section?: SettingsSection) => {
    if (section) {
      setSettingsSection(section);
    }
    setStudioView("settings");
    mainScrollRef.current?.scrollTo({ top: 0 });
  }, []);

  const handleBackToHome = useCallback(() => {
    setStudioView("home");
    mainScrollRef.current?.scrollTo({ top: 0 });
  }, []);

  const handleViewModeChange = useCallback(
    (next: "home" | "settings") => {
      if (next === "settings") {
        handleOpenSettings();
      } else {
        handleBackToHome();
      }
    },
    [handleBackToHome, handleOpenSettings],
  );

  const refreshSecretKeys = useCallback(async () => {
    if (!inDesktop) return;
    const seq = ++secretKeysSeqRef.current;
    try {
      const keys = await listSecretKeys();
      if (mountedRef.current && secretKeysSeqRef.current === seq) {
        setConfiguredSecretKeys(keys);
      }
    } catch {
      if (mountedRef.current && secretKeysSeqRef.current === seq) {
        setConfiguredSecretKeys([]);
      }
    }
  }, [inDesktop]);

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
        if (!mountedRef.current) return;
        setStatus(nextStatus);
        const nextSettings = await getSettings();
        if (!mountedRef.current) return;
        setSettings(nextSettings);
        if (
          isInitial &&
          !window.localStorage.getItem("fictil.lang") &&
          (nextSettings.language === "zh-CN" || nextSettings.language === "en")
        ) {
          applyDocumentLang(nextSettings.language);
          void i18nRef.current.changeLanguage(nextSettings.language);
        }

        if (nextStatus.fictil_root) {
          const [nextRuntimes] = await Promise.all([
            listRuntimeStatus(),
            isInitial ? Promise.resolve() : refreshSecretKeys(),
          ]);
          if (mountedRef.current) {
            setRuntimes(nextRuntimes);
          }
        } else {
          secretKeysSeqRef.current += 1;
          setRuntimes([]);
          setConfiguredSecretKeys([]);
          setStudioView("home");
          setAssistantOpen(false);
          setAssistantStatusSummary({ running: false, pendingApproval: false });
          setHasActionableUpdate(false);
        }
      } catch (err) {
        if (mountedRef.current) {
          setLoadError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [inDesktop, refreshSecretKeys],
  );

  // Fetch secret key names strictly after FictilRoot is initialized.
  useEffect(() => {
    if (isStandaloneCompanion || isPillRoute || !inDesktop || !fictilRoot) {
      secretKeysSeqRef.current += 1;
      setConfiguredSecretKeys([]);
      setStudioView("home");
      setAssistantOpen(false);
      setAssistantStatusSummary({ running: false, pendingApproval: false });
      setHasActionableUpdate(false);
      return;
    }
    void refreshSecretKeys();
  }, [isStandaloneCompanion, isPillRoute, inDesktop, fictilRoot, refreshSecretKeys]);

  // Toggle Studio Home AI Assistant with bare Ctrl+J outside editable controls.
  useEffect(() => {
    if (!isConfigured || studioView !== "home") return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || !stageOverlayStack.isEmpty()) return;
      const target = event.target as HTMLElement | null;
      const hasActiveHotkeyRecorder = Boolean(
        document.querySelector('[data-fictil-hotkey-recording="true"]'),
      );
      if (
        shouldToggleStudioAssistantShortcut(
          {
            ctrlKey: event.ctrlKey,
            altKey: event.altKey,
            shiftKey: event.shiftKey,
            metaKey: event.metaKey,
            key: event.key,
            code: event.code,
            isComposing: event.isComposing,
            target,
          },
          hasActiveHotkeyRecorder,
        )
      ) {
        event.preventDefault();
        setAssistantOpen((prev) => !prev);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isConfigured, studioView]);

  // Allow Escape to return from Settings to Home when no StageOverlay is open.
  useEffect(() => {
    if (!isConfigured || studioView !== "settings") return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.key === "Escape" &&
        !event.defaultPrevented &&
        !event.isComposing &&
        stageOverlayStack.isEmpty()
      ) {
        event.preventDefault();
        handleBackToHome();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isConfigured, studioView, handleBackToHome]);

  // Sync saved language preference for standalone Companion or Pill window without blocking render.
  useEffect(() => {
    if ((!isStandaloneCompanion && !isPillRoute) || !inDesktop) return;
    if (window.localStorage.getItem("fictil.lang")) return;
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
    void listen<Settings>("fictil://settings-updated", (event) => {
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

  const handleLanguageSwitch = useCallback(
    async (nextLang: SupportedLocale) => {
      persistLocalePreference(nextLang);
      await i18n.changeLanguage(nextLang);
      if (inDesktop && status?.fictil_root) {
        try {
          const updated = await saveSettings({ language: nextLang });
          if (mountedRef.current) {
            setSettings(updated);
          }
        } catch {
          // UI language still switched locally even if daemon persistence fails transiently.
        }
      }
    },
    [i18n, inDesktop, status?.fictil_root],
  );

  function handleWizardComplete(nextStatus: DaemonStatus, nextSettings: Settings) {
    setStatus(nextStatus);
    setSettings(nextSettings);
    setStudioView("home");
    window.scrollTo({ top: 0 });
    void refreshState(false);
  }

  // Transparent floating Fictil Pill route (no Studio header).
  if (isPillRoute) {
    return <PillView />;
  }

  // Borderless standalone magnetic Companion window (no Studio header).
  if (isStandaloneCompanion) {
    if (!companionParams.appId) {
      return (
        <main
          className="flex h-dvh w-full items-center justify-center p-5"
          style={{ backgroundColor: "var(--fictil-bg)" }}
        >
          <section className="fictil-card max-w-sm rounded-2xl p-6 text-center">
            <AlertIcon
              className="mx-auto h-7 w-7"
              style={{ color: "var(--fictil-amber)" }}
            />
            <h1 className="mt-3 text-base font-bold">
              {t("companion.missingAppTitle")}
            </h1>
            <p
              className="mt-1.5 text-xs leading-relaxed"
              style={{ color: "var(--fictil-ink-muted)" }}
            >
              {t("companion.missingAppBody")}
            </p>
          </section>
        </main>
      );
    }
    return <CompanionPanel appId={companionParams.appId} standalone />;
  }

  const showSettingsHeader = isConfigured && studioView === "settings";

  return (
    <div className="flex h-dvh flex-col overflow-hidden">
      <header
        data-tauri-drag-region
        onDoubleClick={(e) => {
          if (!inDesktop) return;
          if ((e.target as HTMLElement | null)?.closest("button, a, input")) return;
          void getCurrentWindow().toggleMaximize();
        }}
        className="fictil-drag-strip relative z-50 shrink-0 border-b backdrop-blur-md"
        style={{
          backgroundColor:
            "color-mix(in oklab, var(--fictil-surface) 90%, transparent)",
          borderColor: "var(--fictil-border)",
        }}
      >
        <div
          data-tauri-drag-region
          className="flex w-full items-center justify-between gap-3 px-4 py-2 sm:px-5"
        >
          {showSettingsHeader ? (
            <div data-tauri-drag-region className="flex min-w-0 items-center gap-2.5">
              <button
                type="button"
                onClick={handleBackToHome}
                className="fictil-win-btn inline-flex h-8 shrink-0 items-center gap-1.5 rounded-xl px-2.5 text-xs font-semibold"
              >
                <ArrowLeftIcon className="h-3.5 w-3.5 shrink-0" />
                <span>{t("settings.backToHome")}</span>
              </button>
              <span
                aria-hidden="true"
                className="h-4 w-px shrink-0"
                style={{ backgroundColor: "var(--fictil-border)" }}
              />
              <span
                data-tauri-drag-region
                className="truncate text-sm font-semibold tracking-tight"
              >
                {t("settings.title")}
              </span>
            </div>
          ) : (
            <div data-tauri-drag-region className="flex min-w-0 items-center gap-2.5">
              <FictilMark className="pointer-events-none h-7 w-7 shrink-0" />
              <div
                data-tauri-drag-region
                className="flex items-baseline gap-1.5 leading-none"
              >
                <span
                  data-tauri-drag-region
                  className="text-sm font-bold tracking-tight"
                >
                  {t("brand.name")}
                </span>
                <span
                  data-tauri-drag-region
                  className="text-xs font-medium"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  · {t("brand.subtitle")}
                </span>
              </div>
            </div>
          )}

          <div className="flex items-center gap-2">
            {!isConfigured ? (
              <div
                role="group"
                aria-label={t("nav.switchLanguage")}
                className="flex items-center rounded-xl border p-0.5"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface-muted)",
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
                              backgroundColor: "var(--fictil-accent)",
                              color: "var(--fictil-accent-ink)",
                            }
                          : {
                              color: "var(--fictil-ink-muted)",
                            }
                      }
                    >
                      {label}
                    </button>
                  );
                })}
              </div>
            ) : (
              studioView === "home" && (
                <>
                  <button
                    type="button"
                    aria-pressed={assistantOpen}
                    aria-label={
                      !assistantOpen && assistantStatusSummary.pendingApproval
                        ? `${t("studioAssistant.toggleAria")} (${t("studioAssistant.status.awaiting_approval")})`
                        : !assistantOpen && assistantStatusSummary.running
                          ? `${t("studioAssistant.toggleAria")} (${t("studioAssistant.status.running")})`
                          : t("studioAssistant.toggleAria")
                    }
                    title={t("studioAssistant.toggleAria")}
                    onClick={() => setAssistantOpen((prev) => !prev)}
                    className="fictil-win-btn inline-flex h-8 shrink-0 items-center gap-1.5 rounded-xl border px-2.5 text-xs font-semibold"
                    style={
                      assistantOpen
                        ? {
                            backgroundColor: "var(--fictil-accent-soft)",
                            borderColor:
                              "color-mix(in oklab, var(--fictil-accent) 32%, transparent)",
                            color: "var(--fictil-accent)",
                          }
                        : { borderColor: "transparent" }
                    }
                  >
                    <SparkIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t("studioAssistant.toggleLabel")}</span>
                    {!assistantOpen && assistantStatusSummary.pendingApproval ? (
                      <span
                        aria-hidden="true"
                        className="h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: "var(--fictil-amber)",
                          forcedColorAdjust: "none",
                        }}
                      />
                    ) : !assistantOpen && assistantStatusSummary.running ? (
                      <span
                        aria-hidden="true"
                        className="h-2 w-2 shrink-0 rounded-full motion-safe:animate-pulse"
                        style={{
                          backgroundColor: "var(--fictil-accent)",
                          forcedColorAdjust: "none",
                        }}
                      />
                    ) : null}
                  </button>
                  <button
                    type="button"
                    onClick={() => handleOpenSettings("general")}
                    aria-label={
                      !aiKeyConfigured && hasActionableUpdate
                        ? `${t("settings.openAria")} (${t("settings.aiNotConfiguredAria")}, ${t("settings.updateAvailableAria")})`
                        : !aiKeyConfigured
                          ? `${t("settings.openAria")} (${t("settings.aiNotConfiguredAria")})`
                          : hasActionableUpdate
                            ? `${t("settings.openAria")} (${t("settings.updateAvailableAria")})`
                            : t("settings.openAria")
                    }
                    className="fictil-win-btn inline-flex h-8 shrink-0 items-center gap-1.5 rounded-xl px-2.5 text-xs font-semibold"
                  >
                    <SettingsIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t("settings.openLabel")}</span>
                    {!aiKeyConfigured ? (
                      <span
                        aria-hidden="true"
                        className="h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: "var(--fictil-amber)",
                          forcedColorAdjust: "none",
                        }}
                      />
                    ) : hasActionableUpdate ? (
                      <span
                        aria-hidden="true"
                        className="h-2 w-2 shrink-0 rounded-full"
                        style={{
                          backgroundColor: "var(--fictil-accent)",
                          forcedColorAdjust: "none",
                        }}
                      />
                    ) : null}
                  </button>
                </>
              )
            )}

            {inDesktop && (
              <>
                <span
                  aria-hidden="true"
                  className="mx-0.5 h-5 w-px shrink-0"
                  style={{ backgroundColor: "var(--fictil-border)" }}
                />
                <div className="flex items-center gap-0.5">
                  <button
                    type="button"
                    title={t("nav.window.minimize")}
                    aria-label={t("nav.window.minimize")}
                    onClick={() => void getCurrentWindow().minimize()}
                    className="fictil-win-btn inline-flex h-8 w-8 items-center justify-center rounded-lg"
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
                    className="fictil-win-btn inline-flex h-8 w-8 items-center justify-center rounded-lg"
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
                    className="fictil-win-btn-close inline-flex h-8 w-8 items-center justify-center rounded-lg"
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
          id="fictil-main-content"
          ref={mainScrollRef}
          className={
            isConfigured
              ? "flex min-h-0 flex-1 overflow-hidden"
              : "fictil-scroll min-h-0 flex-1 overflow-y-auto"
          }
        >
          {!inDesktop ? (
            <div className="mx-auto max-w-xl px-5 py-14">
              <section className="fictil-card rounded-2xl p-7 text-center">
                <AlertIcon
                  className="mx-auto h-8 w-8"
                  style={{ color: "var(--fictil-amber)" }}
                />
                <h1 className="mt-3 text-lg font-semibold">
                  {t("common.browserPreviewTitle")}
                </h1>
                <p
                  className="mt-2 text-sm leading-relaxed"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("common.browserPreviewBody")}
                </p>
              </section>
            </div>
          ) : loading ? (
            <div className="flex min-h-[55vh] flex-col items-center justify-center gap-3 px-5">
              <RefreshIcon
                className="h-6 w-6 animate-spin"
                style={{ color: "var(--fictil-accent)" }}
              />
              <p className="text-sm" style={{ color: "var(--fictil-ink-muted)" }}>
                {t("common.loading")}
              </p>
            </div>
          ) : loadError || !status || !settings ? (
            <div className="mx-auto max-w-xl px-5 py-14">
              <section
                role="alert"
                className="fictil-card rounded-2xl border p-6"
                style={{ borderColor: "var(--fictil-danger)" }}
              >
                <div className="flex items-start gap-3">
                  <AlertIcon
                    className="mt-0.5 h-5 w-5 shrink-0"
                    style={{ color: "var(--fictil-danger)" }}
                  />
                  <div className="min-w-0 flex-1">
                    <h1 className="text-base font-semibold">
                      {t("common.errorPrefix")}
                    </h1>
                    <p
                      className="font-mono-tech mt-1 break-words text-xs"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {loadError ?? "Unknown daemon error"}
                    </p>
                    <button
                      type="button"
                      onClick={() => void refreshState(true)}
                      className="mt-4 inline-flex min-h-10 items-center rounded-xl px-4 py-2 text-sm font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-accent)",
                        color: "var(--fictil-accent-ink)",
                      }}
                    >
                      {t("common.retry")}
                    </button>
                  </div>
                </div>
              </section>
            </div>
          ) : !status.fictil_root ? (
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
              viewMode={studioView}
              settingsSection={settingsSection}
              currentLocale={currentLocale}
              configuredSecretKeys={configuredSecretKeys}
              assistantOpen={assistantOpen}
              onAssistantOpenChange={setAssistantOpen}
              onAssistantStatusSummaryChange={setAssistantStatusSummary}
              onViewModeChange={handleViewModeChange}
              onSettingsSectionChange={setSettingsSection}
              onLanguageSwitch={handleLanguageSwitch}
              onRefresh={() => void refreshState(false)}
              onStatusChange={setStatus}
              onSettingsChange={setSettings}
              onSecretKeysChange={handleSecretKeysChange}
              onActionableUpdateChange={setHasActionableUpdate}
            />
          )}
        </main>
        <div
          id="fictil-stage-overlay"
          className="pointer-events-none absolute inset-0 z-40 overflow-hidden"
        />
      </div>
    </div>
  );
}

export default App;
