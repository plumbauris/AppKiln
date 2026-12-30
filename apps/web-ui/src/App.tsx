import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  KilnMark,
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
  listRuntimeStatus,
  saveSettings,
} from "./lib/kilnApi";
import type { DaemonStatus, RuntimeStatus, Settings } from "./lib/kilnApi";
import { OnboardingWizard } from "./pages/OnboardingWizard";
import { StudioDashboard } from "./pages/StudioDashboard";

type AppRoute = "/studio" | "/companion";

function normalizeRoute(pathname: string): AppRoute {
  if (pathname === "/companion") {
    return "/companion";
  }
  return "/studio";
}

export function App() {
  const { t, i18n } = useTranslation();
  const [route, setRoute] = useState<AppRoute>(() => normalizeRoute(window.location.pathname));

  const [status, setStatus] = useState<DaemonStatus | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [runtimes, setRuntimes] = useState<RuntimeStatus[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const inDesktop = isDesktopRuntime();
  const currentLocale: SupportedLocale = i18n.language === "en" ? "en" : "zh-CN";
  const i18nRef = useRef(i18n);
  i18nRef.current = i18n;

  useEffect(() => {
    const target = normalizeRoute(window.location.pathname);
    if (window.location.pathname !== target) {
      window.history.replaceState(null, "", target);
    }
    const handlePopState = () => {
      setRoute(normalizeRoute(window.location.pathname));
    };
    window.addEventListener("popstate", handlePopState);
    return () => window.removeEventListener("popstate", handlePopState);
  }, []);

  const navigate = useCallback((next: AppRoute) => {
    if (window.location.pathname !== next) {
      window.history.pushState(null, "", next);
    }
    window.scrollTo({ top: 0 });
    setRoute(next);
  }, []);

  const refreshState = useCallback(async (isInitial: boolean) => {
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
        const nextRuntimes = await listRuntimeStatus();
        setRuntimes(nextRuntimes);
      } else {
        setRuntimes([]);
      }
    } catch (err) {
      setLoadError(extractErrorMessage(err));
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  }, [inDesktop]);

  useEffect(() => {
    void refreshState(true);
  }, [refreshState]);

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

  return (
    <div className="flex min-h-screen flex-col">
      <header
        className="sticky top-0 z-10 border-b backdrop-blur-md"
        style={{
          backgroundColor: "color-mix(in oklab, var(--kiln-surface) 90%, transparent)",
          borderColor: "var(--kiln-border)",
        }}
      >
        <div className="mx-auto flex max-w-5xl items-center justify-between gap-4 px-5 py-3">
          <div className="flex items-center gap-3">
            <KilnMark className="h-8 w-8 shrink-0" />
            <div className="leading-tight">
              <div className="flex items-baseline gap-1.5">
                <span className="text-sm font-bold tracking-tight">{t("brand.name")}</span>
                <span className="text-xs font-medium" style={{ color: "var(--kiln-ink-muted)" }}>
                  · {t("brand.subtitle")}
                </span>
              </div>
              <p className="hidden text-[11px] sm:block" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("brand.tagline")}
              </p>
            </div>
          </div>

          <div className="flex items-center gap-2 sm:gap-3">
            <nav aria-label="Primary" className="flex items-center gap-1 rounded-xl p-1" style={{ backgroundColor: "var(--kiln-surface-muted)" }}>
              {(["/studio", "/companion"] as const).map((item) => {
                const active = route === item;
                const label = item === "/studio" ? t("nav.studio") : t("nav.companion");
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
          </div>
        </div>
      </header>

      <main className="flex-1">
        {route === "/companion" ? (
          <div className="mx-auto max-w-2xl px-5 py-12">
            <section className="kiln-card rounded-2xl p-7 text-center sm:p-10">
              <div
                className="mx-auto flex h-12 w-12 items-center justify-center rounded-2xl"
                style={{
                  backgroundColor: "var(--kiln-accent-soft)",
                  color: "var(--kiln-accent)",
                }}
              >
                <SparkIcon className="h-6 w-6" />
              </div>
              <span
                className="mt-4 inline-block rounded-full px-3 py-1 text-xs font-semibold"
                style={{
                  backgroundColor: "var(--kiln-amber-soft)",
                  color: "var(--kiln-amber)",
                }}
              >
                {t("companion.badge")}
              </span>
              <h1 className="mt-3 text-2xl font-bold tracking-tight">{t("companion.title")}</h1>
              <p className="mt-1.5 text-sm font-medium" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("companion.subtitle")}
              </p>
              <p className="mx-auto mt-4 max-w-lg text-sm leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
                {t("companion.description")}
              </p>

              <ul className="mx-auto mt-6 max-w-md space-y-2.5 text-left text-sm">
                {(["docked", "vision", "rollback"] as const).map((key) => (
                  <li
                    key={key}
                    className="flex items-start gap-2.5 rounded-xl px-3.5 py-2.5"
                    style={{ backgroundColor: "var(--kiln-surface-muted)" }}
                  >
                    <span
                      className="mt-1.5 h-2 w-2 shrink-0 rounded-full"
                      style={{ backgroundColor: "var(--kiln-accent)" }}
                      aria-hidden="true"
                    />
                    <span>{t(`companion.features.${key}`)}</span>
                  </li>
                ))}
              </ul>

              <button
                type="button"
                onClick={() => navigate("/studio")}
                className="mt-7 inline-flex min-h-11 items-center rounded-xl px-5 py-2.5 text-sm font-semibold transition"
                style={{
                  backgroundColor: "var(--kiln-accent)",
                  color: "var(--kiln-accent-ink)",
                }}
              >
                {t("companion.backToStudio")}
              </button>
            </section>
          </div>
        ) : !inDesktop ? (
          <div className="mx-auto max-w-xl px-5 py-14">
            <section className="kiln-card rounded-2xl p-7 text-center">
              <AlertIcon
                className="mx-auto h-8 w-8"
                style={{ color: "var(--kiln-amber)" }}
              />
              <h1 className="mt-3 text-lg font-semibold">{t("common.browserPreviewTitle")}</h1>
              <p className="mt-2 text-sm leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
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
                  <h1 className="text-base font-semibold">{t("common.errorPrefix")}</h1>
                  <p className="font-mono-tech mt-1 break-words text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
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
    </div>
  );
}

export default App;
