import { invoke, isTauri } from "@tauri-apps/api/core";

export const MAX_KILN_ROOT_LEN = 120;

export type KilnRootValidationError =
  | "empty"
  | "non_ascii"
  | "whitespace"
  | "too_long"
  | "not_absolute"
  | "invalid_chars"
  | null;

const WINDOWS_DRIVE_ROOT_RE = /^(?:[A-Za-z]:[\\/]|\\\\\?\\[A-Za-z]:\\)/;
const WINDOWS_INVALID_SEG_CHARS_RE = /[<>:"|?*]/;

export function getKilnRootValidationError(raw: string): KilnRootValidationError {
  if (raw.length === 0) {
    return "empty";
  }
  for (let i = 0; i < raw.length; i += 1) {
    const code = raw.charCodeAt(i);
    if (code > 0x7f) {
      return "non_ascii";
    }
    if (code <= 0x20 || code === 0x7f) {
      return "whitespace";
    }
  }
  if (raw.length > MAX_KILN_ROOT_LEN) {
    return "too_long";
  }
  const match = WINDOWS_DRIVE_ROOT_RE.exec(raw);
  if (!match) {
    return "not_absolute";
  }
  const rest = raw.slice(match[0].length);
  const segments = rest.split(/[\\/]/);
  for (const seg of segments) {
    if (seg === ".." || WINDOWS_INVALID_SEG_CHARS_RE.test(seg)) {
      return "invalid_chars";
    }
  }
  return null;
}

/**
 * Mirrors `kiln_core::KilnRoot::validate_path`:
 * non-empty absolute Windows drive path, printable pure ASCII without
 * whitespace/control chars, no invalid Windows chars or `..`, length <= 120.
 */
export function isValidAsciiRootPath(raw: string): boolean {
  return getKilnRootValidationError(raw) === null;
}

export type UiLanguage = "auto" | "zh-CN" | "en";

export type MirrorPreset = "global" | "china" | "custom";

export interface MirrorConfig {
  npmRegistry: string | null;
  pypiIndexUrl: string | null;
  uvPythonMirror: string | null;
  githubProxyPrefix: string | null;
}

export interface Settings {
  language: UiLanguage;
  mirrorPreset: MirrorPreset;
  mirrorConfig: MirrorConfig;
  inheritSystemProxy: boolean;
  idleExitSecs: number;
  trayKeepAlive: boolean;
  borderWidthPx: number;
  borderVisible: boolean;
}

export interface DaemonStatus {
  pid: number;
  gateway_port: number;
  pac_url: string;
  kiln_root: string | null;
  active_clients: number;
  running_apps: string[];
}

export type RuntimeKind = "uv" | "node" | "pnpm" | "min_git";

export interface RuntimeStatus {
  kind: RuntimeKind;
  version: string;
  installed: boolean;
  installed_version: string | null;
  binary_path: string;
}

export interface KilnRootValidationResult {
  valid: boolean;
  error: string | null;
}

export interface LaunchDemoResult {
  app_id: string;
  origin: string;
  pac_url: string;
  runner_pid: number;
  index_path: string;
}

export type ByokProvider = "openai" | "anthropic" | "gemini";

export const BYOK_SECRET_KEYS: Record<ByokProvider, string> = {
  openai: "OPENAI_API_KEY",
  anthropic: "ANTHROPIC_API_KEY",
  gemini: "GEMINI_API_KEY",
};

export const CHINA_MIRROR_URLS = {
  pypi: "https://pypi.tuna.tsinghua.edu.cn/simple",
  npm: "https://registry.npmmirror.com",
  uvPython:
    "https://mirror.nju.edu.cn/github-release/astral-sh/python-build-standalone/",
} as const;

export function isDesktopRuntime(): boolean {
  try {
    return isTauri();
  } catch {
    return false;
  }
}

export function extractErrorMessage(err: unknown): string {
  if (typeof err === "string") {
    return err;
  }
  if (err instanceof Error) {
    return err.message;
  }
  return String(err);
}

export async function getDaemonStatus(): Promise<DaemonStatus> {
  return invoke<DaemonStatus>("get_daemon_status");
}

export async function suggestKilnRoot(): Promise<string | null> {
  return invoke<string | null>("suggest_kiln_root");
}

export async function validateKilnRoot(
  path: string,
): Promise<KilnRootValidationResult> {
  return invoke<KilnRootValidationResult>("validate_kiln_root", { path });
}

export async function configureKilnRoot(path: string): Promise<DaemonStatus> {
  return invoke<DaemonStatus>("configure_kiln_root", { path });
}

export async function getSettings(): Promise<Settings> {
  return invoke<Settings>("get_settings");
}

export async function saveSettings(
  settings: Partial<Settings>,
): Promise<Settings> {
  return invoke<Settings>("save_settings", { settings });
}

export async function saveByokSecret(
  key: string,
  value: string,
): Promise<{ ok: boolean; key: string }> {
  return invoke<{ ok: boolean; key: string }>("save_byok_secret", {
    key,
    value,
  });
}

export async function listRuntimeStatus(): Promise<RuntimeStatus[]> {
  return invoke<RuntimeStatus[]>("list_runtime_status");
}

export async function launchM0DemoWindow(): Promise<LaunchDemoResult> {
  return invoke<LaunchDemoResult>("launch_m0_demo_window");
}
