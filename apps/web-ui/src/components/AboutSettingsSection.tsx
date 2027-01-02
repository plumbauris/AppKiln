import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  CopyIcon,
  DownloadIcon,
  ExternalLinkIcon,
  FolderIcon,
  FictilMark,
  RefreshIcon,
  ShieldCheckIcon,
} from "./Icons";
import {
  buildDiagnosticsSummary,
  formatByteProgress,
  parseReleaseNotes,
  parseRunningAppsInstallError,
} from "../lib/about";
import type { ReleaseNoteInline } from "../lib/about";
import {
  cancelUpdateDownload,
  checkForUpdates,
  downloadUpdate,
  extractErrorMessage,
  getUpdateState,
  installDownloadedUpdate,
  isDesktopRuntime,
  openExternalUrl,
  revealUpdateInstaller,
  saveSettings,
  skipUpdateVersion,
} from "../lib/fictilApi";
import type {
  AppMeta,
  DaemonStatus,
  RuntimeStatus,
  Settings,
  UpdateChannel,
  UpdateStateSnapshot,
} from "../lib/fictilApi";

export interface AboutSettingsSectionProps {
  appMeta: AppMeta | null;
  updateState: UpdateStateSnapshot | null;
  settings: Settings;
  status: DaemonStatus;
  runtimes: readonly RuntimeStatus[];
  appCount: number;
  runningAppCount: number;
  onSettingsChange: (next: Settings) => void;
  onUpdateStateChange: (next: UpdateStateSnapshot) => void;
}

const SWITCH_ATTRS = { switch: "" } as Record<string, string>;

const FALLBACK_URLS = {
  repoUrl: "https://github.com/plumbauris/Fictil",
  releasesUrl: "https://github.com/plumbauris/Fictil/releases",
  issuesUrl: "https://github.com/plumbauris/Fictil/issues",
  licenseUrl: "https://github.com/plumbauris/Fictil/blob/main/LICENSE",
} as const;

function formatPlatformLabel(platform: string): string {
  return platform.toLowerCase() === "windows" ? "Windows" : platform;
}

function formatArchLabel(arch: string): string {
  const lower = arch.toLowerCase();
  if (lower === "x86_64") return "x64";
  if (lower === "aarch64") return "ARM64";
  return arch;
}

function formatTimestamp(
  iso: string | null | undefined,
  locale: string,
  includeTime: boolean,
): string | null {
  if (!iso) return null;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return null;
  try {
    return new Intl.DateTimeFormat(
      locale,
      includeTime
        ? { dateStyle: "medium", timeStyle: "short" }
        : { dateStyle: "medium" },
    ).format(date);
  } catch {
    return iso;
  }
}

function renderInlineTokens(
  tokens: readonly ReleaseNoteInline[],
  keyPrefix: string,
) {
  return tokens.map((token, idx) => {
    const key = `${keyPrefix}-${idx}`;
    if (token.kind === "code") {
      return (
        <code
          key={key}
          className="font-mono-tech mx-0.5 rounded px-1.5 py-0.5 text-[11px]"
          style={{
            backgroundColor: "var(--fictil-surface-muted)",
            color: "var(--fictil-ink)",
          }}
        >
          {token.text}
        </code>
      );
    }
    if (token.kind === "strong") {
      return (
        <strong
          key={key}
          className="font-semibold"
          style={{ color: "var(--fictil-ink)" }}
        >
          {renderInlineTokens(token.children, key)}
        </strong>
      );
    }
    return <span key={key}>{token.text}</span>;
  });
}

function ReleaseNotesContent({
  notes,
  locale,
  emptyLabel,
}: {
  notes: string;
  locale: "zh-CN" | "en";
  emptyLabel: string;
}) {
  const blocks = parseReleaseNotes(notes, locale);
  if (blocks.length === 0) {
    return (
      <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
        {emptyLabel}
      </p>
    );
  }

  return (
    <div className="space-y-2.5 text-xs leading-relaxed">
      {blocks.map((block, idx) => {
        const key = `rn-${idx}`;
        if (block.kind === "heading") {
          const HeadingTag = block.level <= 2 ? "h3" : "h4";
          return (
            <HeadingTag
              key={key}
              className="pt-1 text-xs font-bold first:pt-0"
              style={{ color: "var(--fictil-ink)" }}
            >
              {renderInlineTokens(block.inlines, key)}
            </HeadingTag>
          );
        }
        if (block.kind === "code") {
          return (
            <pre
              key={key}
              className="font-mono-tech overflow-x-auto rounded-lg p-2.5 text-[11px]"
              style={{
                backgroundColor: "var(--fictil-surface-muted)",
                color: "var(--fictil-ink)",
              }}
            >
              <code>{block.text}</code>
            </pre>
          );
        }
        if (block.kind === "list") {
          const ListTag = block.ordered ? "ol" : "ul";
          return (
            <ListTag
              key={key}
              className={`space-y-1.5 pl-4 ${
                block.ordered ? "list-decimal" : "list-disc"
              }`}
            >
              {block.items.map((item, itemIdx) => {
                const itemKey = `${key}-i${itemIdx}`;
                return (
                  <li key={itemKey} className="space-y-1">
                    <div>{renderInlineTokens(item.inlines, itemKey)}</div>
                    {item.children.length > 0 && (
                      <ul
                        className="list-[circle] space-y-1 pl-4 text-[11.5px]"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {item.children.map((child, childIdx) => {
                          const childKey = `${itemKey}-c${childIdx}`;
                          return (
                            <li key={childKey}>
                              {renderInlineTokens(child.inlines, childKey)}
                            </li>
                          );
                        })}
                      </ul>
                    )}
                  </li>
                );
              })}
            </ListTag>
          );
        }
        return (
          <p key={key} style={{ color: "var(--fictil-ink)" }}>
            {renderInlineTokens(block.inlines, key)}
          </p>
        );
      })}
    </div>
  );
}

export function AboutSettingsSection({
  appMeta,
  updateState,
  settings,
  status,
  runtimes,
  appCount,
  runningAppCount,
  onSettingsChange,
  onUpdateStateChange,
}: AboutSettingsSectionProps) {
  const { t, i18n } = useTranslation();
  const locale = i18n.language === "en" ? "en" : "zh-CN";
  const mountedRef = useRef(true);
  const copyTimerRef = useRef<number | null>(null);
  const channelDescId = useId();
  const autoCheckHintId = useId();

  const [copiedDiagnostics, setCopiedDiagnostics] = useState(false);
  const [copyStatusText, setCopyStatusText] = useState("");
  const [savingPrefs, setSavingPrefs] = useState(false);
  const [busyAction, setBusyAction] = useState<
    "check" | "download" | "cancel" | "install" | "skip" | "link" | null
  >(null);
  const [localError, setLocalError] = useState<string | null>(null);
  const [runningAppsConfirm, setRunningAppsConfirm] = useState<{
    count: number;
    names: string[];
  } | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (updateState?.status !== "ready_to_install") {
      setRunningAppsConfirm(null);
    }
  }, [updateState?.status]);

  const currentVersion =
    appMeta?.version ?? updateState?.currentVersion ?? "0.4.0";
  const activeChannel: UpdateChannel =
    updateState?.channel ?? settings.updateChannel ?? "stable";
  const autoUpdateEnabled = settings.autoUpdateEnabled ?? true;
  const skippedVersion =
    updateState !== null
      ? updateState.skippedVersion
      : (settings.skippedUpdateVersion ?? null);
  const updateStatus = updateState?.status ?? "idle";
  const isChecking = updateStatus === "checking" || busyAction === "check";
  const isDownloading = updateStatus === "downloading";
  const daemonHealthy = status.pid > 0;
  const availableRelease = updateState?.availableRelease ?? null;
  const downloadedUpdate = updateState?.downloadedUpdate ?? null;
  const downloadProgress = updateState?.downloadProgress ?? null;
  const isAvailableSkipped = Boolean(
    availableRelease &&
      skippedVersion &&
      availableRelease.version === skippedVersion,
  );

  const platformLabel = formatPlatformLabel(appMeta?.osPlatform ?? "windows");
  const archLabel = formatArchLabel(appMeta?.buildArch ?? "x86_64");
  const licenseName = appMeta?.license ?? "Apache-2.0";
  const repoUrl = appMeta?.repoUrl ?? FALLBACK_URLS.repoUrl;
  const releasesUrl = appMeta?.releasesUrl ?? FALLBACK_URLS.releasesUrl;
  const issuesUrl = appMeta?.issuesUrl ?? FALLBACK_URLS.issuesUrl;
  const licenseUrl = appMeta?.licenseUrl ?? FALLBACK_URLS.licenseUrl;

  const progressPercent = (() => {
    if (!downloadProgress) return null;
    if (
      downloadProgress.percent !== null &&
      Number.isFinite(downloadProgress.percent)
    ) {
      return Math.min(100, Math.max(0, Math.round(downloadProgress.percent)));
    }
    if (downloadProgress.totalBytes && downloadProgress.totalBytes > 0) {
      return Math.min(
        100,
        Math.max(
          0,
          Math.round(
            (downloadProgress.downloadedBytes / downloadProgress.totalBytes) *
              100,
          ),
        ),
      );
    }
    return null;
  })();

  const toggleBtnStyle = (active: boolean) =>
    active
      ? {
          backgroundColor: "var(--fictil-accent)",
          borderColor: "var(--fictil-accent)",
          color: "var(--fictil-accent-ink)",
        }
      : {
          backgroundColor: "var(--fictil-surface-muted)",
          borderColor: "var(--fictil-border)",
          color: "var(--fictil-ink)",
        };

  async function handleCopyDiagnostics() {
    setLocalError(null);
    const summary = buildDiagnosticsSummary({
      appMeta,
      updateState,
      settings,
      status,
      runtimes,
      appCount,
      runningAppCount,
    });
    if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) {
      setLocalError(t("about.diagnostics.copyFailed"));
      return;
    }
    try {
      await navigator.clipboard.writeText(summary);
      if (!mountedRef.current) return;
      setCopiedDiagnostics(true);
      setCopyStatusText(t("about.diagnostics.copiedAnnouncement"));
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        if (mountedRef.current) {
          setCopiedDiagnostics(false);
          setCopyStatusText("");
        }
        copyTimerRef.current = null;
      }, 2000);
    } catch {
      if (mountedRef.current) {
        setLocalError(t("about.diagnostics.copyFailed"));
      }
    }
  }

  async function handleCheckUpdates() {
    setLocalError(null);
    setBusyAction("check");
    try {
      const next = await checkForUpdates(true);
      if (mountedRef.current) {
        onUpdateStateChange(next);
      }
    } catch (err) {
      if (mountedRef.current) {
        setLocalError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setBusyAction((cur) => (cur === "check" ? null : cur));
      }
    }
  }

  async function handleAutoUpdateToggle(checked: boolean) {
    setLocalError(null);
    setSavingPrefs(true);
    try {
      const nextSettings = await saveSettings({ autoUpdateEnabled: checked });
      onSettingsChange(nextSettings);
      if (isDesktopRuntime()) {
        const latestState = await getUpdateState().catch(() => null);
        if (latestState && mountedRef.current) {
          onUpdateStateChange(latestState);
        }
      }
    } catch (err) {
      if (mountedRef.current) {
        setLocalError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setSavingPrefs(false);
      }
    }
  }

  async function handleChannelSwitch(nextChannel: UpdateChannel) {
    if (
      nextChannel === activeChannel ||
      savingPrefs ||
      isDownloading ||
      busyAction === "download"
    ) {
      return;
    }
    setLocalError(null);
    setRunningAppsConfirm(null);
    setSavingPrefs(true);
    try {
      const nextSettings = await saveSettings({ updateChannel: nextChannel });
      onSettingsChange(nextSettings);
      if (isDesktopRuntime()) {
        setBusyAction("check");
        try {
          const checkedState = await checkForUpdates(true);
          if (mountedRef.current) {
            onUpdateStateChange(checkedState);
          }
        } catch (err) {
          const fallbackState = await getUpdateState().catch(() => null);
          if (fallbackState && mountedRef.current) {
            onUpdateStateChange(fallbackState);
          }
          if (mountedRef.current) {
            setLocalError(extractErrorMessage(err));
          }
        } finally {
          if (mountedRef.current) {
            setBusyAction((cur) => (cur === "check" ? null : cur));
          }
        }
      }
    } catch (err) {
      if (mountedRef.current) {
        setLocalError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setSavingPrefs(false);
      }
    }
  }

  async function handleDownloadUpdate() {
    setLocalError(null);
    setBusyAction("download");
    try {
      const next = await downloadUpdate();
      if (mountedRef.current) {
        onUpdateStateChange(next);
      }
    } catch (err) {
      if (mountedRef.current) {
        setLocalError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setBusyAction((cur) => (cur === "download" ? null : cur));
      }
    }
  }

  async function handleCancelDownload() {
    setLocalError(null);
    setBusyAction("cancel");
    try {
      const next = await cancelUpdateDownload();
      if (mountedRef.current) {
        onUpdateStateChange(next);
      }
    } catch (err) {
      if (mountedRef.current) {
        setLocalError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setBusyAction((cur) => (cur === "cancel" ? null : cur));
      }
    }
  }

  async function handleInstall(allowStopRunningApps: boolean) {
    setLocalError(null);
    setBusyAction("install");
    try {
      await installDownloadedUpdate(allowStopRunningApps);
      if (mountedRef.current) {
        setRunningAppsConfirm(null);
      }
    } catch (err) {
      if (!mountedRef.current) return;
      const message = extractErrorMessage(err);
      const confirmReq = !allowStopRunningApps
        ? parseRunningAppsInstallError(message)
        : null;
      if (confirmReq) {
        setRunningAppsConfirm(confirmReq);
      } else {
        setLocalError(message);
      }
    } finally {
      if (mountedRef.current) {
        setBusyAction((cur) => (cur === "install" ? null : cur));
      }
    }
  }

  async function handleSkipVersion(version: string | null) {
    setLocalError(null);
    setBusyAction("skip");
    try {
      const next = await skipUpdateVersion(version);
      if (mountedRef.current) {
        onUpdateStateChange(next);
        onSettingsChange({
          ...settings,
          skippedUpdateVersion: next.skippedVersion,
        });
      }
    } catch (err) {
      if (mountedRef.current) {
        setLocalError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setBusyAction((cur) => (cur === "skip" ? null : cur));
      }
    }
  }

  async function handleOpenUrl(url: string) {
    setLocalError(null);
    setBusyAction("link");
    try {
      await openExternalUrl(url);
    } catch (err) {
      if (mountedRef.current) {
        setLocalError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setBusyAction((cur) => (cur === "link" ? null : cur));
      }
    }
  }

  async function handleRevealInstaller(filePath: string) {
    setLocalError(null);
    setBusyAction("link");
    try {
      await revealUpdateInstaller(filePath);
    } catch (err) {
      if (mountedRef.current) {
        setLocalError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setBusyAction((cur) => (cur === "link" ? null : cur));
      }
    }
  }

  const lastCheckedFormatted = formatTimestamp(
    updateState?.lastCheckedAt,
    locale,
    true,
  );
  const publishedFormatted = formatTimestamp(
    availableRelease?.publishedAt,
    locale,
    false,
  );

  return (
    <div className="space-y-4">
      {localError && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-2xl border px-4 py-3 text-xs"
          style={{
            backgroundColor: "var(--fictil-danger-soft)",
            borderColor: "var(--fictil-danger)",
            color: "var(--fictil-danger)",
          }}
        >
          <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
          <span className="min-w-0 break-words">{localError}</span>
        </div>
      )}

      {/* Card 1: Product & Environment Overview */}
      <section className="fictil-surface-elevated rounded-2xl p-5">
        <div className="flex flex-wrap items-start justify-between gap-4">
          <div className="flex min-w-0 items-start gap-3.5">
            <FictilMark className="h-11 w-11 shrink-0" />
            <div className="min-w-0 space-y-1.5">
              <div className="flex flex-wrap items-center gap-2">
                <h2 className="text-base font-bold tracking-tight">
                  {t("brand.name")} · {t("brand.subtitle")}
                </h2>
                <span
                  aria-label={t("about.overview.versionAria", {
                    version: currentVersion,
                  })}
                  className="font-mono-tech inline-flex items-center rounded-full border px-2.5 py-0.5 text-[11px] font-semibold"
                  style={{
                    backgroundColor: "var(--fictil-surface-muted)",
                    borderColor: "var(--fictil-border)",
                    color: "var(--fictil-ink)",
                  }}
                >
                  v{currentVersion}
                </span>
                <span
                  aria-label={t("about.overview.channelAria", {
                    channel: t(`about.channels.${activeChannel}`),
                  })}
                  className="inline-flex items-center rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                  style={{
                    backgroundColor:
                      activeChannel === "preview"
                        ? "var(--fictil-amber-soft)"
                        : "var(--fictil-accent-soft)",
                    color:
                      activeChannel === "preview"
                        ? "var(--fictil-amber)"
                        : "var(--fictil-accent)",
                  }}
                >
                  {t(`about.channels.${activeChannel}`)}
                </span>
              </div>
              <p
                className="text-xs leading-relaxed"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("about.overview.tagline")}
              </p>
              <p
                className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-[11px]"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                <span>
                  {t("about.overview.metaLine", {
                    platform: platformLabel,
                    arch: archLabel,
                    license: licenseName,
                  })}
                </span>
                <span aria-hidden="true">·</span>
                <span
                  className="font-semibold"
                  style={{
                    color: daemonHealthy
                      ? "var(--fictil-sage)"
                      : "var(--fictil-danger)",
                  }}
                >
                  {daemonHealthy
                    ? t("about.overview.daemonHealthy")
                    : t("about.overview.daemonUnavailable")}
                </span>
              </p>
            </div>
          </div>

          <div className="flex shrink-0 flex-col items-end gap-1">
            <button
              type="button"
              onClick={() => void handleCopyDiagnostics()}
              className="fictil-glass-btn inline-flex min-h-9 shrink-0 items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold"
              style={
                copiedDiagnostics
                  ? {
                      borderColor: "var(--fictil-sage)",
                      color: "var(--fictil-sage)",
                    }
                  : undefined
              }
            >
              {copiedDiagnostics ? (
                <CheckIcon className="h-3.5 w-3.5 shrink-0" />
              ) : (
                <CopyIcon className="h-3.5 w-3.5 shrink-0" />
              )}
              <span>
                {copiedDiagnostics
                  ? t("about.diagnostics.copied")
                  : t("about.diagnostics.copy")}
              </span>
            </button>
            <span aria-live="polite" className="visually-hidden">
              {copyStatusText}
            </span>
          </div>
        </div>
      </section>

      {/* Card 2: Dual-Channel Software Update Center */}
      <section className="fictil-surface-elevated space-y-4 rounded-2xl p-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h2 className="text-sm font-semibold">{t("about.updates.title")}</h2>
          <button
            type="button"
            disabled={
              isChecking ||
              isDownloading ||
              busyAction === "download" ||
              savingPrefs
            }
            onClick={() => void handleCheckUpdates()}
            className="inline-flex min-h-9 shrink-0 items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-semibold transition disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
              color: "var(--fictil-ink)",
            }}
          >
            <RefreshIcon
              className={`h-3.5 w-3.5 shrink-0 ${isChecking ? "motion-safe:animate-spin" : ""}`}
            />
            <span>
              {isChecking
                ? t("about.updates.checkingBtn")
                : t("about.updates.check")}
            </span>
          </button>
        </div>

        <label
          className="flex cursor-pointer items-start justify-between gap-4 rounded-xl border p-3.5"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-bg)",
          }}
        >
          <span className="min-w-0">
            <span className="block text-xs font-semibold">
              {t("about.updates.autoCheckLabel")}
            </span>
            <span
              id={autoCheckHintId}
              className="mt-0.5 block text-[11px] leading-relaxed"
              style={{ color: "var(--fictil-ink-muted)" }}
            >
              {t("about.updates.autoCheckHint")}
            </span>
          </span>
          <input
            type="checkbox"
            checked={autoUpdateEnabled}
            disabled={savingPrefs}
            aria-describedby={autoCheckHintId}
            onChange={(e) => void handleAutoUpdateToggle(e.target.checked)}
            className="fictil-switch mt-0.5"
            {...SWITCH_ATTRS}
          />
        </label>

        <div className="space-y-2">
          <fieldset className="border-0 p-0">
            <legend
              className="mb-1.5 text-xs font-semibold"
              style={{ color: "var(--fictil-ink)" }}
            >
              {t("about.channels.legend")}
            </legend>
            <div className="flex flex-wrap items-center gap-1.5">
              {(["stable", "preview"] as const).map((channel) => {
                const active = activeChannel === channel;
                return (
                  <button
                    key={channel}
                    type="button"
                    disabled={
                      savingPrefs ||
                      isChecking ||
                      isDownloading ||
                      busyAction === "download"
                    }
                    aria-pressed={active}
                    aria-describedby={channelDescId}
                    onClick={() => void handleChannelSwitch(channel)}
                    className="min-h-9 rounded-lg border px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                    style={toggleBtnStyle(active)}
                  >
                    {t(`about.channels.${channel}`)}
                  </button>
                );
              })}
            </div>
          </fieldset>
          <p
            id={channelDescId}
            className="text-[11px] leading-relaxed"
            style={{ color: "var(--fictil-ink-muted)" }}
          >
            {activeChannel === "preview"
              ? t("about.channels.previewDesc")
              : t("about.channels.stableDesc")}
          </p>
        </div>

        {/* Dynamic Update Status Region */}
        <div
          className="space-y-3 rounded-xl border p-4"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-bg)",
          }}
        >
          {(updateStatus === "idle" || updateStatus === "up_to_date") && (
            <div className="space-y-2">
              <div
                aria-live="polite"
                className="flex flex-wrap items-center gap-2 text-xs font-semibold"
                style={{ color: "var(--fictil-sage)" }}
              >
                <CheckIcon className="h-4 w-4 shrink-0" />
                <span>
                  {t("about.updates.upToDate", { version: currentVersion })}
                </span>
              </div>
              {updateState?.noReleasesForChannel && (
                <p
                  className="text-[11px] leading-relaxed"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {t("about.updates.noReleasesForChannel")}
                </p>
              )}
              <p
                className="text-[11px]"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {lastCheckedFormatted
                  ? t("about.updates.lastChecked", {
                      time: lastCheckedFormatted,
                    })
                  : t("about.updates.neverChecked")}
              </p>
              {skippedVersion && (
                <div className="flex flex-wrap items-center gap-2 pt-1 text-[11px]">
                  <span style={{ color: "var(--fictil-ink-muted)" }}>
                    {t("about.updates.skippedNotice", {
                      version: skippedVersion,
                    })}
                  </span>
                  <button
                    type="button"
                    disabled={busyAction === "skip"}
                    onClick={() => void handleSkipVersion(null)}
                    className="font-semibold underline underline-offset-2 disabled:opacity-60"
                    style={{ color: "var(--fictil-accent)" }}
                  >
                    {t("about.updates.resumeReminder")}
                  </button>
                </div>
              )}
            </div>
          )}

          {updateStatus === "checking" && (
            <div
              aria-live="polite"
              className="flex items-center gap-2 text-xs font-medium"
              style={{ color: "var(--fictil-ink-muted)" }}
            >
              <RefreshIcon
                className="h-4 w-4 shrink-0 motion-safe:animate-spin"
                style={{ color: "var(--fictil-accent)" }}
              />
              <span>{t("about.updates.checking")}</span>
            </div>
          )}

          {updateStatus === "available" && availableRelease && (
            <div className="space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div
                  aria-live="polite"
                  className="flex flex-wrap items-center gap-2 text-xs"
                >
                  <span className="font-mono-tech font-bold">
                    v{currentVersion} → v{availableRelease.version}
                  </span>
                  {availableRelease.isPrerelease && (
                    <span
                      className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-amber-soft)",
                        color: "var(--fictil-amber)",
                      }}
                    >
                      {t("about.channels.prereleaseBadge")}
                    </span>
                  )}
                  {isAvailableSkipped && (
                    <span
                      className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: "var(--fictil-surface-muted)",
                        color: "var(--fictil-ink-muted)",
                      }}
                    >
                      {t("about.updates.skippedBadge")}
                    </span>
                  )}
                </div>
                {publishedFormatted && (
                  <span
                    className="text-[11px]"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    {t("about.updates.publishedAt", {
                      date: publishedFormatted,
                    })}
                  </span>
                )}
              </div>

              <div
                className="fictil-scroll max-h-64 overflow-y-auto break-words rounded-xl border p-4"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface)",
                  color: "var(--fictil-ink)",
                }}
              >
                <ReleaseNotesContent
                  notes={availableRelease.notes}
                  locale={locale}
                  emptyLabel={t("about.updates.emptyNotes")}
                />
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {availableRelease.installerAsset ? (
                  <button
                    type="button"
                    disabled={busyAction === "download"}
                    onClick={() => void handleDownloadUpdate()}
                    className="inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                    style={{
                      backgroundColor: "var(--fictil-accent)",
                      color: "var(--fictil-accent-ink)",
                    }}
                  >
                    <DownloadIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>
                      {availableRelease.installerAsset.sizeBytes > 0
                        ? t("about.updates.download", {
                            size: formatByteProgress(
                              availableRelease.installerAsset.sizeBytes,
                              null,
                            ),
                          })
                        : t("about.updates.downloadFallback")}
                    </span>
                  </button>
                ) : (
                  <button
                    type="button"
                    disabled={busyAction === "link"}
                    onClick={() =>
                      void handleOpenUrl(availableRelease.htmlUrl || releasesUrl)
                    }
                    className="inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                    style={{
                      backgroundColor: "var(--fictil-accent)",
                      color: "var(--fictil-accent-ink)",
                    }}
                  >
                    <ExternalLinkIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t("about.updates.openReleasePage")}</span>
                  </button>
                )}

                {isAvailableSkipped ? (
                  <button
                    type="button"
                    disabled={busyAction === "skip"}
                    onClick={() => void handleSkipVersion(null)}
                    className="fictil-glass-btn min-h-9 rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-60"
                  >
                    {t("about.updates.resumeReminder")}
                  </button>
                ) : (
                  <button
                    type="button"
                    disabled={busyAction === "skip"}
                    onClick={() =>
                      void handleSkipVersion(availableRelease.version)
                    }
                    className="fictil-glass-btn min-h-9 rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-60"
                  >
                    {t("about.updates.skipVersion")}
                  </button>
                )}

                {availableRelease.installerAsset && (
                  <button
                    type="button"
                    disabled={busyAction === "link"}
                    onClick={() =>
                      void handleOpenUrl(availableRelease.htmlUrl || releasesUrl)
                    }
                    className="inline-flex min-h-9 items-center gap-1.5 rounded-xl px-2.5 py-1.5 text-xs font-medium transition hover:bg-[var(--fictil-surface-muted)] disabled:opacity-60"
                    style={{ color: "var(--fictil-ink-muted)" }}
                  >
                    <ExternalLinkIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t("about.updates.viewOnGitHub")}</span>
                  </button>
                )}
              </div>
            </div>
          )}

          {updateStatus === "downloading" && (
            <div className="space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                <span className="font-semibold">
                  {availableRelease
                    ? t("about.updates.downloading", {
                        version: availableRelease.version,
                      })
                    : t("about.updates.downloadingGeneric")}
                </span>
                <span
                  className="font-mono-tech text-[11px]"
                  style={{ color: "var(--fictil-ink-muted)" }}
                >
                  {progressPercent !== null ? `${progressPercent}% · ` : ""}
                  {formatByteProgress(
                    downloadProgress?.downloadedBytes ?? 0,
                    downloadProgress?.totalBytes ?? null,
                  )}
                </span>
              </div>

              <div
                role="progressbar"
                aria-label={t("about.updates.progressAria")}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={progressPercent ?? undefined}
                className="h-2.5 w-full overflow-hidden rounded-full border"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface-muted)",
                }}
              >
                <div
                  className={`h-full rounded-full transition-[width] duration-200 ${
                    progressPercent === null ? "w-2/5 motion-safe:animate-pulse" : ""
                  }`}
                  style={{
                    width:
                      progressPercent !== null ? `${progressPercent}%` : undefined,
                    backgroundColor: "var(--fictil-accent)",
                  }}
                />
              </div>

              <div className="flex justify-end">
                <button
                  type="button"
                  disabled={busyAction === "cancel"}
                  onClick={() => void handleCancelDownload()}
                  className="fictil-glass-btn min-h-8 rounded-xl px-3 py-1 text-xs font-semibold disabled:opacity-60"
                >
                  {t("about.updates.cancelDownload")}
                </button>
              </div>
            </div>
          )}

          {updateStatus === "ready_to_install" && downloadedUpdate && (
            <div className="space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div
                  aria-live="polite"
                  className="flex items-center gap-2 text-xs font-semibold"
                  style={{ color: "var(--fictil-sage)" }}
                >
                  <CheckIcon className="h-4 w-4 shrink-0" />
                  <span>
                    {t("about.updates.readyTitle", {
                      version: downloadedUpdate.version,
                    })}
                  </span>
                </div>

                {downloadedUpdate.checksumStatus === "verified" ? (
                  <span
                    className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                    style={{
                      backgroundColor: "var(--fictil-sage-soft)",
                      color: "var(--fictil-sage)",
                    }}
                  >
                    <ShieldCheckIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t("about.updates.checksumVerified")}</span>
                  </span>
                ) : (
                  <span
                    className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                    style={{
                      backgroundColor: "var(--fictil-amber-soft)",
                      color: "var(--fictil-amber)",
                    }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t("about.updates.checksumUnavailable")}</span>
                  </span>
                )}
              </div>

              {runningAppsConfirm && (
                <div
                  role="alert"
                  className="space-y-2.5 rounded-xl border p-3 text-xs"
                  style={{
                    backgroundColor: "var(--fictil-amber-soft)",
                    borderColor: "var(--fictil-amber)",
                    color: "var(--fictil-ink)",
                  }}
                >
                  <p className="leading-relaxed">
                    {runningAppsConfirm.names.length > 0
                      ? t("about.updates.runningAppsConfirm", {
                          count: runningAppsConfirm.count,
                          names: runningAppsConfirm.names.join(
                            locale === "zh-CN" ? "、" : ", ",
                          ),
                        })
                      : t("about.updates.runningAppsConfirmNoNames", {
                          count: runningAppsConfirm.count,
                        })}
                  </p>
                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      disabled={busyAction === "install"}
                      onClick={() => void handleInstall(true)}
                      className="min-h-8 rounded-lg px-3 py-1 text-xs font-semibold transition disabled:opacity-60"
                      style={{
                        backgroundColor: "var(--fictil-accent)",
                        color: "var(--fictil-accent-ink)",
                      }}
                    >
                      {t("about.updates.confirmStopAndInstall")}
                    </button>
                    <button
                      type="button"
                      disabled={busyAction === "install"}
                      onClick={() => setRunningAppsConfirm(null)}
                      className="fictil-glass-btn min-h-8 rounded-lg px-3 py-1 text-xs font-semibold disabled:opacity-60"
                    >
                      {t("common.cancel")}
                    </button>
                  </div>
                </div>
              )}

              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  disabled={busyAction === "install"}
                  onClick={() => void handleInstall(false)}
                  className="inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3.5 py-1.5 text-xs font-semibold transition disabled:opacity-60"
                  style={{
                    backgroundColor: "var(--fictil-accent)",
                    color: "var(--fictil-accent-ink)",
                  }}
                >
                  <RefreshIcon
                    className={`h-3.5 w-3.5 shrink-0 ${
                      busyAction === "install" ? "motion-safe:animate-spin" : ""
                    }`}
                  />
                  <span>
                    {busyAction === "install"
                      ? t("about.updates.installing")
                      : t("about.updates.installNow")}
                  </span>
                </button>
                <button
                  type="button"
                  disabled={busyAction === "link"}
                  onClick={() =>
                    void handleRevealInstaller(downloadedUpdate.filePath)
                  }
                  className="fictil-glass-btn inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-60"
                >
                  <FolderIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>{t("about.updates.revealInstaller")}</span>
                </button>
              </div>
            </div>
          )}

          {updateStatus === "error" && (
            <div
              role="alert"
              className="space-y-3 rounded-xl border p-3.5 text-xs"
              style={{
                backgroundColor: "var(--fictil-danger-soft)",
                borderColor: "var(--fictil-danger)",
                color: "var(--fictil-danger)",
              }}
            >
              <div className="flex items-start gap-2">
                <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                <div className="min-w-0 space-y-0.5">
                  <p className="font-semibold">
                    {t("about.updates.errorTitle")}
                  </p>
                  <p className="break-words text-[11px] opacity-90">
                    {updateState?.error || t("about.updates.errorFallback")}
                  </p>
                </div>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  disabled={isChecking}
                  onClick={() => void handleCheckUpdates()}
                  className="min-h-8 rounded-lg border px-3 py-1 text-xs font-semibold transition disabled:opacity-60"
                  style={{
                    borderColor: "var(--fictil-danger)",
                    backgroundColor: "var(--fictil-surface)",
                    color: "var(--fictil-danger)",
                  }}
                >
                  {t("about.updates.retryCheck")}
                </button>
                <button
                  type="button"
                  disabled={busyAction === "link"}
                  onClick={() => void handleOpenUrl(releasesUrl)}
                  className="inline-flex min-h-8 items-center gap-1.5 rounded-lg border px-3 py-1 text-xs font-semibold transition disabled:opacity-60"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface)",
                    color: "var(--fictil-ink)",
                  }}
                >
                  <ExternalLinkIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>{t("about.updates.openReleases")}</span>
                </button>
              </div>
            </div>
          )}
        </div>
      </section>

      {/* Card 3: Project Links */}
      <section className="fictil-surface-elevated space-y-4 rounded-2xl p-5">
        <div>
          <h2 className="text-sm font-semibold">{t("about.resources.title")}</h2>
          <p
            className="mt-0.5 text-xs"
            style={{ color: "var(--fictil-ink-muted)" }}
          >
            {t("about.resources.subtitle")}
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {(
            [
              { label: t("about.resources.repo"), url: repoUrl },
              { label: t("about.resources.releases"), url: releasesUrl },
              { label: t("about.resources.issues"), url: issuesUrl },
              {
                label: t("about.resources.license", { license: licenseName }),
                url: licenseUrl,
              },
            ] as const
          ).map((item) => (
            <button
              key={item.url}
              type="button"
              disabled={busyAction === "link"}
              onClick={() => void handleOpenUrl(item.url)}
              className="fictil-glass-btn inline-flex min-h-9 items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-60"
            >
              <span>{item.label}</span>
              <ExternalLinkIcon className="h-3.5 w-3.5 shrink-0 opacity-75" />
            </button>
          ))}
        </div>
      </section>
    </div>
  );
}
