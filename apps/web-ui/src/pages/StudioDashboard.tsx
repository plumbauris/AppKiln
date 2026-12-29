import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  ClockIcon,
  CopyIcon,
  FolderIcon,
  GlobeIcon,
  LaunchIcon,
  RefreshIcon,
} from "../components/Icons";
import {
  extractErrorMessage,
  getDaemonStatus,
  launchM0DemoWindow,
  saveSettings,
} from "../lib/kilnApi";
import type {
  DaemonStatus,
  LaunchDemoResult,
  MirrorPreset,
  RuntimeStatus,
  Settings,
} from "../lib/kilnApi";

interface StudioDashboardProps {
  status: DaemonStatus;
  settings: Settings;
  runtimes: RuntimeStatus[];
  refreshing: boolean;
  onRefresh: () => void;
  onStatusChange: (next: DaemonStatus) => void;
  onSettingsChange: (next: Settings) => void;
}

export function StudioDashboard({
  status,
  settings,
  runtimes,
  refreshing,
  onRefresh,
  onStatusChange,
  onSettingsChange,
}: StudioDashboardProps) {
  const { t } = useTranslation();
  const [launching, setLaunching] = useState(false);
  const [launchResult, setLaunchResult] = useState<LaunchDemoResult | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [savingPrefs, setSavingPrefs] = useState(false);
  const [copiedField, setCopiedField] = useState<"root" | "pac" | null>(null);

  const runningAppCount = status.running_apps.length;

  useEffect(() => {
    if (runningAppCount === 0) return;
    let active = true;
    const timer = window.setInterval(() => {
      void getDaemonStatus()
        .then((next) => {
          if (active) onStatusChange(next);
        })
        .catch(() => {
          // Ignore transient poll error; user can click Refresh.
        });
    }, 2000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [runningAppCount, onStatusChange]);

  async function handleLaunchDemo() {
    setActionError(null);
    setLaunching(true);
    try {
      const result = await launchM0DemoWindow();
      setLaunchResult(result);
      onRefresh();
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setLaunching(false);
    }
  }

  async function handleMirrorChange(preset: MirrorPreset) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ mirrorPreset: preset });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleProxyToggle(checked: boolean) {
    setActionError(null);
    setSavingPrefs(true);
    try {
      const next = await saveSettings({ inheritSystemProxy: checked });
      onSettingsChange(next);
    } catch (err) {
      setActionError(extractErrorMessage(err));
    } finally {
      setSavingPrefs(false);
    }
  }

  async function handleCopy(value: string, field: "root" | "pac") {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedField(field);
      window.setTimeout(() => {
        setCopiedField((cur) => (cur === field ? null : cur));
      }, 1600);
    } catch {
      // Clipboard may be unavailable outside secure contexts.
    }
  }

  return (
    <div className="mx-auto max-w-5xl space-y-6 px-5 py-7 sm:py-9">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <span
            className="inline-flex items-center gap-1.5 rounded-full px-3 py-1 text-xs font-semibold"
            style={{
              backgroundColor: "var(--kiln-sage-soft)",
              color: "var(--kiln-sage)",
            }}
          >
            <CheckIcon className="h-3.5 w-3.5" />
            <span>{t("dashboard.eyebrow")}</span>
          </span>
          <h1 className="mt-2.5 text-2xl font-bold tracking-tight sm:text-3xl">
            {t("dashboard.title")}
          </h1>
          <p className="mt-1 text-sm" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("dashboard.subtitle")}
          </p>
        </div>

        <button
          type="button"
          onClick={onRefresh}
          disabled={refreshing}
          className="inline-flex min-h-10 items-center gap-2 rounded-xl border px-3.5 py-2 text-sm font-medium transition disabled:opacity-60"
          style={{
            borderColor: "var(--kiln-border-strong)",
            backgroundColor: "var(--kiln-surface)",
          }}
        >
          <RefreshIcon className={`h-4 w-4 ${refreshing ? "animate-spin" : ""}`} />
          <span>{refreshing ? t("common.refreshing") : t("common.refresh")}</span>
        </button>
      </div>

      {actionError && (
        <div
          role="alert"
          className="flex items-start gap-2.5 rounded-xl border px-4 py-3 text-sm"
          style={{
            backgroundColor: "var(--kiln-danger-soft)",
            borderColor: "var(--kiln-danger)",
            color: "var(--kiln-danger)",
          }}
        >
          <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
          <span>
            {t("common.errorPrefix")}: {actionError}
          </span>
        </div>
      )}

      {/* Primary KPI / Infrastructure Grid */}
      <div className="grid gap-4 md:grid-cols-3">
        <section className="kiln-card rounded-2xl p-5">
          <div className="flex items-center justify-between gap-2">
            <h2 className="text-sm font-semibold">{t("dashboard.daemonCardTitle")}</h2>
            <span
              className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-xs font-semibold"
              style={{
                backgroundColor: "var(--kiln-sage-soft)",
                color: "var(--kiln-sage)",
              }}
            >
              <CheckIcon className="h-3 w-3" />
              {t("dashboard.statusRunning")}
            </span>
          </div>
          <dl className="mt-4 grid grid-cols-3 gap-3 text-xs">
            <div>
              <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.pidLabel")}</dt>
              <dd className="font-mono-tech mt-1 text-lg font-semibold">{status.pid}</dd>
            </div>
            <div>
              <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.clientsLabel")}</dt>
              <dd className="font-mono-tech mt-1 text-lg font-semibold">
                {status.active_clients}
              </dd>
            </div>
            <div>
              <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.runningAppsLabel")}</dt>
              <dd className="font-mono-tech mt-1 text-lg font-semibold">
                {status.running_apps.length}
              </dd>
            </div>
          </dl>
        </section>

        <section className="kiln-card rounded-2xl p-5">
          <div className="flex items-center gap-2">
            <GlobeIcon className="h-4 w-4" style={{ color: "var(--kiln-accent)" }} />
            <h2 className="text-sm font-semibold">{t("dashboard.gatewayCardTitle")}</h2>
          </div>
          <dl className="mt-4 space-y-2.5 text-xs">
            <div className="flex items-baseline justify-between gap-2">
              <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.portLabel")}</dt>
              <dd className="font-mono-tech text-base font-semibold">
                127.0.0.1:{status.gateway_port}
              </dd>
            </div>
            <div>
              <div className="flex items-center justify-between gap-2">
                <dt style={{ color: "var(--kiln-ink-muted)" }}>{t("dashboard.pacLabel")}</dt>
                <button
                  type="button"
                  onClick={() => void handleCopy(status.pac_url, "pac")}
                  className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium"
                  style={{ color: "var(--kiln-accent)" }}
                >
                  <CopyIcon />
                  {copiedField === "pac" ? t("common.copied") : t("common.copy")}
                </button>
              </div>
              <dd
                className="font-mono-tech mt-1 truncate rounded-lg px-2.5 py-1.5 text-[11px]"
                style={{ backgroundColor: "var(--kiln-surface-muted)" }}
                title={status.pac_url}
              >
                {status.pac_url}
              </dd>
            </div>
          </dl>
        </section>

        <section className="kiln-card rounded-2xl p-5">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <FolderIcon className="h-4 w-4" style={{ color: "var(--kiln-accent)" }} />
              <h2 className="text-sm font-semibold">{t("dashboard.rootCardTitle")}</h2>
            </div>
            {status.kiln_root && (
              <button
                type="button"
                onClick={() => void handleCopy(status.kiln_root ?? "", "root")}
                className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium"
                style={{ color: "var(--kiln-accent)" }}
              >
                <CopyIcon />
                {copiedField === "root" ? t("common.copied") : t("common.copy")}
              </button>
            )}
          </div>
          <p
            className="font-mono-tech mt-4 break-all rounded-lg px-3 py-2 text-sm font-medium"
            style={{ backgroundColor: "var(--kiln-surface-muted)" }}
          >
            {status.kiln_root ?? "—"}
          </p>
          <p className="mt-2.5 text-xs leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("dashboard.rootHint")}
          </p>
        </section>
      </div>

      {/* End-to-End M0 Verification Callout */}
      <section
        className="kiln-card overflow-hidden rounded-2xl border-l-4 p-6"
        style={{ borderLeftColor: "var(--kiln-accent)" }}
      >
        <div className="flex flex-col gap-5 sm:flex-row sm:items-center sm:justify-between">
          <div className="max-w-2xl">
            <span
              className="inline-block rounded-full px-2.5 py-0.5 text-xs font-semibold"
              style={{
                backgroundColor: "var(--kiln-accent-soft)",
                color: "var(--kiln-accent)",
              }}
            >
              {t("dashboard.verifyCard.badge")}
            </span>
            <h2 className="mt-2 text-lg font-semibold">{t("dashboard.verifyCard.title")}</h2>
            <p className="mt-1.5 text-sm leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("dashboard.verifyCard.description")}
            </p>
          </div>
          <button
            type="button"
            onClick={() => void handleLaunchDemo()}
            disabled={launching}
            className="inline-flex min-h-12 shrink-0 items-center justify-center gap-2 rounded-xl px-5 py-3 text-sm font-semibold transition disabled:opacity-60"
            style={{
              backgroundColor: "var(--kiln-accent)",
              color: "var(--kiln-accent-ink)",
            }}
          >
            <LaunchIcon className="h-4 w-4" />
            <span>
              {launching
                ? t("dashboard.verifyCard.launching")
                : t("dashboard.verifyCard.action")}
            </span>
          </button>
        </div>

        {launchResult && (
          <div
            role="status"
            className="mt-5 rounded-xl border p-4 text-xs"
            style={{
              backgroundColor: "var(--kiln-sage-soft)",
              borderColor: "var(--kiln-sage)",
            }}
          >
            <div
              className="flex items-center gap-1.5 text-sm font-semibold"
              style={{ color: "var(--kiln-sage)" }}
            >
              <CheckIcon className="h-4 w-4" />
              <span>{t("dashboard.verifyCard.launchedTitle")}</span>
            </div>
            <dl className="mt-3 grid gap-2 sm:grid-cols-3">
              <div>
                <dt style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("dashboard.verifyCard.originLabel")}
                </dt>
                <dd className="font-mono-tech mt-0.5 font-semibold">{launchResult.origin}</dd>
              </div>
              <div>
                <dt style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("dashboard.verifyCard.runnerPidLabel")}
                </dt>
                <dd className="font-mono-tech mt-0.5 font-semibold">{launchResult.runner_pid}</dd>
              </div>
              <div>
                <dt style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("dashboard.verifyCard.indexLabel")}
                </dt>
                <dd className="font-mono-tech mt-0.5 truncate" title={launchResult.index_path}>
                  {launchResult.index_path}
                </dd>
              </div>
            </dl>
            <p className="mt-2.5" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("dashboard.verifyCard.relaunchHint")}
            </p>
          </div>
        )}
      </section>

      {/* Portable Runtimes Grid */}
      <section className="space-y-3">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <h2 className="text-lg font-semibold">{t("dashboard.runtimes.title")}</h2>
          <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("dashboard.runtimes.subtitle")}
          </p>
        </div>

        <div className="grid gap-3.5 sm:grid-cols-2 lg:grid-cols-4">
          {runtimes.map((rt) => (
            <article key={rt.kind} className="kiln-card flex flex-col justify-between rounded-2xl p-4">
              <div>
                <div className="flex items-start justify-between gap-2">
                  <h3 className="text-sm font-semibold">
                    {t(`dashboard.runtimes.labels.${rt.kind}`)}
                  </h3>
                  <span
                    className="inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                    style={
                      rt.installed
                        ? {
                            backgroundColor: "var(--kiln-sage-soft)",
                            color: "var(--kiln-sage)",
                          }
                        : {
                            backgroundColor: "var(--kiln-amber-soft)",
                            color: "var(--kiln-amber)",
                          }
                    }
                  >
                    {rt.installed ? (
                      <CheckIcon className="h-3 w-3" />
                    ) : (
                      <ClockIcon className="h-3 w-3" />
                    )}
                    {rt.installed
                      ? t("dashboard.runtimes.installed")
                      : t("dashboard.runtimes.notInstalled")}
                  </span>
                </div>
                <dl className="mt-3 space-y-1.5 text-xs">
                  <div className="flex justify-between gap-2">
                    <dt style={{ color: "var(--kiln-ink-muted)" }}>
                      {t("dashboard.runtimes.targetVersion")}
                    </dt>
                    <dd className="font-mono-tech font-medium">{rt.version}</dd>
                  </div>
                  {rt.installed_version && (
                    <div className="flex justify-between gap-2">
                      <dt style={{ color: "var(--kiln-ink-muted)" }}>
                        {t("dashboard.runtimes.installedVersion")}
                      </dt>
                      <dd className="font-mono-tech font-medium">{rt.installed_version}</dd>
                    </div>
                  )}
                </dl>
              </div>
              <p
                className="font-mono-tech mt-3 truncate rounded-lg px-2 py-1 text-[11px]"
                style={{
                  backgroundColor: "var(--kiln-surface-muted)",
                  color: "var(--kiln-ink-muted)",
                }}
                title={rt.binary_path}
              >
                {rt.binary_path}
              </p>
            </article>
          ))}
        </div>
      </section>

      {/* Quick Preferences Strip */}
      <section className="kiln-card rounded-2xl p-5">
        <div className="flex flex-wrap items-center justify-between gap-4">
          <div>
            <h2 className="text-sm font-semibold">{t("dashboard.prefs.title")}</h2>
            <p className="mt-0.5 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("dashboard.prefs.idlePolicy")}:{" "}
              <span className="font-mono-tech font-medium">
                {settings.idleExitSecs}
                {t("dashboard.secondsUnit")}
              </span>
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-4">
            <fieldset className="flex items-center gap-1.5 border-0 p-0">
              <legend className="visually-hidden">{t("dashboard.prefs.mirrorLabel")}</legend>
              {(["global", "china"] as const).map((preset) => {
                const active = settings.mirrorPreset === preset;
                return (
                  <button
                    key={preset}
                    type="button"
                    disabled={savingPrefs}
                    aria-pressed={active}
                    onClick={() => void handleMirrorChange(preset)}
                    className="rounded-lg border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                    style={
                      active
                        ? {
                            backgroundColor: "var(--kiln-accent)",
                            borderColor: "var(--kiln-accent)",
                            color: "var(--kiln-accent-ink)",
                          }
                        : {
                            backgroundColor: "var(--kiln-surface-muted)",
                            borderColor: "var(--kiln-border)",
                            color: "var(--kiln-ink)",
                          }
                    }
                  >
                    {t(`dashboard.prefs.${preset}`)}
                  </button>
                );
              })}
              {settings.mirrorPreset === "custom" && (
                <span
                  className="rounded-lg border px-3 py-1.5 text-xs font-semibold"
                  style={{
                    backgroundColor: "var(--kiln-accent-soft)",
                    borderColor: "var(--kiln-accent)",
                    color: "var(--kiln-accent)",
                  }}
                >
                  {t("dashboard.prefs.custom")}
                </span>
              )}
            </fieldset>

            <label className="flex cursor-pointer items-center gap-2 text-xs font-medium">
              <input
                type="checkbox"
                checked={settings.inheritSystemProxy}
                disabled={savingPrefs}
                onChange={(e) => void handleProxyToggle(e.target.checked)}
                className="kiln-accent-check h-4 w-4"
              />
              <span>{t("dashboard.prefs.proxyToggle")}</span>
            </label>
          </div>
        </div>
      </section>
    </div>
  );
}
