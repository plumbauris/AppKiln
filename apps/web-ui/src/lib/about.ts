import type {
  AppMeta,
  DaemonStatus,
  RuntimeStatus,
  Settings,
  UpdateStateSnapshot,
} from "./fictilApi";

const RUNNING_APPS_CONFIRM_RE =
  /RUNNING_APPS_CONFIRM_REQUIRED:(\d+):([^\r\n]*)/;
const WINDOWS_DRIVE_PREFIX_RE = /^(?:\\\\\?\\)?([A-Za-z]:)(?:[\\/]|$)/;

const KB = 1024;
const MB = 1024 * 1024;

export interface DiagnosticsSummaryInput {
  appMeta: AppMeta | null;
  updateState: UpdateStateSnapshot | null;
  settings: Settings;
  status: DaemonStatus;
  runtimes: readonly RuntimeStatus[];
  appCount: number;
  runningAppCount: number;
}

/**
 * Returns true when an unskipped update is available or already downloaded and ready to install.
 */
export function hasActionableUpdate(
  state: UpdateStateSnapshot | null,
): boolean {
  if (!state || !state.availableRelease) {
    return false;
  }
  if (state.status !== "available" && state.status !== "ready_to_install") {
    return false;
  }
  return state.availableRelease.version !== state.skippedVersion;
}

/**
 * Returns true only while a background check or download is actively progressing.
 */
export function shouldPollUpdateState(
  state: UpdateStateSnapshot | null,
): boolean {
  return (
    state !== null &&
    (state.status === "checking" || state.status === "downloading")
  );
}

/**
 * Parses `RUNNING_APPS_CONFIRM_REQUIRED:<count>:<comma-separated names>`,
 * even when wrapped inside a Tauri/RPC error prefix.
 */
export function parseRunningAppsInstallError(
  rawError: string,
): { count: number; names: string[] } | null {
  const match = RUNNING_APPS_CONFIRM_RE.exec(rawError);
  if (!match) {
    return null;
  }
  const count = Number.parseInt(match[1], 10);
  if (!Number.isFinite(count) || count < 0) {
    return null;
  }
  const names = match[2]
    .split(",")
    .map((item) => item.trim())
    .filter((item) => item.length > 0);
  return { count, names };
}

function describeFictilRootDriveOnly(fictilRoot: string | null): string {
  const trimmed = fictilRoot?.trim();
  if (!trimmed) {
    return "not configured";
  }
  const driveMatch = WINDOWS_DRIVE_PREFIX_RE.exec(trimmed);
  if (driveMatch) {
    return `configured (${driveMatch[1].toUpperCase()})`;
  }
  return "configured";
}

/**
 * Builds a shareable diagnostics summary containing only safe version, platform,
 * daemon/gateway state, runtime versions, and app counts. Never includes secret
 * values, secret key names, API URLs, proxy credentials, or full file paths.
 */
export function buildDiagnosticsSummary(
  input: DiagnosticsSummaryInput,
): string {
  const appName = input.appMeta?.appName ?? "Fictil";
  const version =
    input.appMeta?.version ?? input.updateState?.currentVersion ?? "0.3.0-beta.1";
  const channel =
    input.updateState?.channel ?? input.settings.updateChannel ?? "stable";
  const autoUpdate =
    input.updateState?.autoUpdateEnabled ??
    input.settings.autoUpdateEnabled ??
    true;
  const updateStatus = input.updateState?.status ?? "idle";
  const osPlatform = input.appMeta?.osPlatform ?? "windows";
  const buildArch = input.appMeta?.buildArch ?? "x86_64";
  const license = input.appMeta?.license ?? "Apache-2.0";

  const daemonLine =
    input.status.pid > 0
      ? `running (active clients: ${input.status.active_clients})`
      : "unavailable";
  const gatewayLine =
    input.status.gateway_port > 0
      ? `listening (127.0.0.1:${input.status.gateway_port})`
      : "unavailable";

  const installedRuntimes = input.runtimes
    .filter((rt) => rt.installed)
    .map((rt) => `${rt.kind} ${rt.installed_version ?? rt.version}`);
  const runtimesLine =
    installedRuntimes.length > 0 ? installedRuntimes.join(", ") : "none";

  return [
    `App: ${appName} v${version}`,
    `Update Channel: ${channel} (auto-check: ${autoUpdate ? "on" : "off"}, status: ${updateStatus})`,
    `Platform: ${osPlatform} ${buildArch}`,
    "Runtime Shell: Tauri v2",
    `License: ${license}`,
    `Daemon: ${daemonLine}`,
    `Gateway: ${gatewayLine}`,
    `FictilRoot: ${describeFictilRootDriveOnly(input.status.fictil_root)}`,
    `Runtimes: ${runtimesLine}`,
    `Apps: ${input.appCount} total, ${input.runningAppCount} running`,
    `Mirror Preset: ${input.settings.mirrorPreset}`,
    `System Proxy Inheritance: ${input.settings.inheritSystemProxy ? "on" : "off"}`,
  ].join("\n");
}

/**
 * Formats download progress as human-readable MB/KB text (e.g. `7.4 / 17.6 MB` or `4.2 MB`).
 */
export function formatByteProgress(
  downloaded: number,
  total: number | null,
): string {
  const safeDownloaded =
    Number.isFinite(downloaded) && downloaded > 0 ? downloaded : 0;
  const safeTotal =
    total !== null && Number.isFinite(total) && total > 0 ? total : null;

  if (safeTotal !== null) {
    if (safeTotal >= MB || safeDownloaded >= MB) {
      return `${(safeDownloaded / MB).toFixed(1)} / ${(safeTotal / MB).toFixed(1)} MB`;
    }
    return `${Math.round(safeDownloaded / KB)} / ${Math.round(safeTotal / KB)} KB`;
  }

  if (safeDownloaded >= MB) {
    return `${(safeDownloaded / MB).toFixed(1)} MB`;
  }
  return `${Math.round(safeDownloaded / KB)} KB`;
}
