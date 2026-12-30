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

export type AiProviderKind = "openai_compatible" | "anthropic" | "gemini";

export interface AiConfig {
  provider: AiProviderKind;
  model: string;
  baseUrl: string | null;
}

export const AI_PROVIDER_SECRET_KEYS: Record<AiProviderKind, string> = {
  openai_compatible: "OPENAI_API_KEY",
  anthropic: "ANTHROPIC_API_KEY",
  gemini: "GEMINI_API_KEY",
};

export const AI_PROVIDER_DEFAULT_MODELS: Record<AiProviderKind, string> = {
  openai_compatible: "gpt-4o-mini",
  anthropic: "claude-sonnet-4-5",
  gemini: "gemini-2.5-flash",
};

export const AI_PROVIDER_DEFAULT_BASE_URLS: Record<AiProviderKind, string> = {
  openai_compatible: "https://api.openai.com/v1",
  anthropic: "https://api.anthropic.com",
  gemini: "https://generativelanguage.googleapis.com",
};

export function getDefaultModelForProvider(provider: AiProviderKind): string {
  return AI_PROVIDER_DEFAULT_MODELS[provider];
}

export type CustomSecretPairValidationError = "incomplete_custom_env" | null;

export function validateCustomSecretPair(
  rawKey: string,
  rawValue: string,
): CustomSecretPairValidationError {
  const hasKey = rawKey.trim().length > 0;
  const hasValue = rawValue.trim().length > 0;
  if (hasKey !== hasValue) {
    return "incomplete_custom_env";
  }
  return null;
}

export interface AiPreset {
  id: string;
  label: string;
  baseUrl: string;
  model: string;
}

export const AI_OPENAI_PRESETS: readonly AiPreset[] = [
  {
    id: "openai",
    label: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    model: "gpt-4o-mini",
  },
  {
    id: "deepseek",
    label: "DeepSeek",
    baseUrl: "https://api.deepseek.com/v1",
    model: "deepseek-chat",
  },
  {
    id: "openrouter",
    label: "OpenRouter",
    baseUrl: "https://openrouter.ai/api/v1",
    model: "openai/gpt-4o-mini",
  },
  {
    id: "siliconflow",
    label: "SiliconFlow",
    baseUrl: "https://api.siliconflow.cn/v1",
    model: "Qwen/Qwen2.5-72B-Instruct",
  },
  {
    id: "ollama",
    label: "Ollama",
    baseUrl: "http://127.0.0.1:11434/v1",
    model: "qwen2.5-coder:7b",
  },
] as const;

export interface Settings {
  language: UiLanguage;
  mirrorPreset: MirrorPreset;
  mirrorConfig: MirrorConfig;
  ai: AiConfig;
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

// --- M1 Types & Client-side Validation ---

export type AppKind = "web" | "native_gui";
export type AppState = "importing" | "draft" | "installed" | "uninstalling";

export interface AppRecord {
  id: string;
  name: string;
  state: AppState;
  kind: AppKind;
  sandboxPath: string;
  shortcutPaths: string[];
  installedTag: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface BuiltinTemplateInfo {
  id: string;
  name_zh: string;
  name_en: string;
  description_zh: string;
  description_en: string;
  kind: AppKind;
}

export type ImportSourceType = "git" | "local_dir" | "zip" | "template";

export type ImportValidationError =
  | "empty_url"
  | "git_flag_injection"
  | "whitespace_in_url"
  | "forbidden_git_syntax"
  | "unsupported_git_scheme"
  | "embedded_credentials"
  | "invalid_git_port"
  | "http_non_loopback"
  | "invalid_file_url"
  | "empty_path"
  | "path_nul_or_control"
  | "not_zip"
  | "empty_template"
  | null;

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) {
      return true;
    }
  }
  return false;
}

function validateHttpAuthority(
  afterScheme: string,
  requireLoopback: boolean,
): ImportValidationError {
  if (!afterScheme || afterScheme.includes("\\")) {
    return "unsupported_git_scheme";
  }
  const authority = afterScheme.split(/[/?#]/, 1)[0] ?? "";
  if (!authority) {
    return "unsupported_git_scheme";
  }
  if (authority.includes("@")) {
    return "embedded_credentials";
  }
  const colonIdx = authority.indexOf(":");
  let host = authority;
  if (colonIdx !== -1) {
    host = authority.slice(0, colonIdx);
    const port = authority.slice(colonIdx + 1);
    if (!port || !/^[0-9]+$/.test(port)) {
      return "invalid_git_port";
    }
  }
  if (!host) {
    return "unsupported_git_scheme";
  }
  if (requireLoopback && host !== "127.0.0.1") {
    return "http_non_loopback";
  }
  return null;
}

/**
 * Mirrors `kiln_agent::importer::validate_git_url` and source path checks
 * so invalid inputs fail fast with accessible bilingual feedback.
 */
export function validateImportSource(
  sourceType: ImportSourceType,
  rawValue: string,
): ImportValidationError {
  const trimmed = rawValue.trim();

  if (sourceType === "template") {
    return trimmed.length === 0 ? "empty_template" : null;
  }

  if (sourceType === "local_dir") {
    if (trimmed.length === 0) return "empty_path";
    if (hasControlChars(trimmed)) return "path_nul_or_control";
    return null;
  }

  if (sourceType === "zip") {
    if (trimmed.length === 0) return "empty_path";
    if (hasControlChars(trimmed)) return "path_nul_or_control";
    if (!trimmed.toLowerCase().endsWith(".zip")) return "not_zip";
    return null;
  }

  // Git URL checks
  if (trimmed.length === 0) return "empty_url";
  if (trimmed.startsWith("-")) return "git_flag_injection";
  for (let i = 0; i < trimmed.length; i += 1) {
    const code = trimmed.charCodeAt(i);
    if (code <= 0x20 || code === 0x7f) {
      return "whitespace_in_url";
    }
  }
  const lower = trimmed.toLowerCase();
  if (
    lower.includes("ext::") ||
    lower.includes("--upload-pack") ||
    lower.includes("--receive-pack") ||
    lower.includes("--exec")
  ) {
    return "forbidden_git_syntax";
  }

  if (trimmed.startsWith("https://")) {
    return validateHttpAuthority(trimmed.slice("https://".length), false);
  }
  if (trimmed.startsWith("http://")) {
    return validateHttpAuthority(trimmed.slice("http://".length), true);
  }
  if (trimmed.startsWith("file://")) {
    const rest = trimmed.slice("file://".length);
    if (rest.includes("\\")) {
      return "invalid_file_url";
    }
    let localPath: string;
    if (rest.startsWith("/")) {
      localPath = rest.slice(1);
    } else if (rest.toLowerCase().startsWith("localhost/")) {
      localPath = rest.slice("localhost/".length);
    } else {
      return "invalid_file_url";
    }
    if (!localPath || localPath.startsWith("/") || localPath.startsWith("-")) {
      return "invalid_file_url";
    }
    return null;
  }

  return "unsupported_git_scheme";
}

export interface SecretRequirement {
  env: string;
  label: string;
  optional: boolean;
  supportsByokProxy: boolean;
}

export type SupportTier = "tier_1" | "tier_1_5";

export type CompatibilityVerdict =
  | {
      status: "supported";
      tier: SupportTier;
      detected_stack: string[];
      suggested_kind: AppKind;
      has_existing_manifest: boolean;
    }
  | {
      status: "unsupported";
      reason_zh: string;
      reason_en: string;
      detected_blockers: string[];
    };

export interface ScanReport {
  verdict: CompatibilityVerdict;
  detected_secrets: SecretRequirement[];
  key_files: string[];
}

export interface ApprovalRequest {
  id: string;
  app_id: string;
  action_kind: string;
  title_zh: string;
  title_en: string;
  summary_zh: string;
  summary_en: string;
  impact_zh: string;
  impact_en: string;
  raw_command: string;
}

export type ApprovalDecision = "allow_once" | "trust_session" | "deny";

export type OnboardingPhase =
  | { phase: "importing" }
  | { phase: "scanning" }
  | { phase: "unsupported" }
  | { phase: "awaiting_secrets" }
  | { phase: "provisioning_runtimes" }
  | { phase: "configuring_with_ai" }
  | { phase: "installing_deps" }
  | { phase: "launching" }
  | { phase: "self_healing"; round: number; max_rounds: number }
  | { phase: "ready" }
  | { phase: "failed" }
  | { phase: "cancelled" };

export function isTerminalOnboardingPhase(phase: OnboardingPhase["phase"]): boolean {
  return (
    phase === "ready" ||
    phase === "unsupported" ||
    phase === "failed" ||
    phase === "cancelled"
  );
}

export interface OnboardingJobSnapshot {
  job_id: string;
  app_id: string;
  phase: OnboardingPhase;
  logs: string[];
  compatibility?: ScanReport;
  pending_approval?: ApprovalRequest;
  pending_secrets?: SecretRequirement[];
  error?: string;
  origin?: string;
}

export interface ImportSourcePayload {
  sourceType: ImportSourceType;
  url?: string;
  path?: string;
  templateId?: string;
  name?: string;
}

export interface ImportSourceResult {
  job_id: string;
  app_id: string;
}

export interface LaunchAppResult {
  app_id: string;
  kind: AppKind;
  origin?: string;
  runner_pid?: number;
  root_pid: number;
}

export interface AppSecretStatus {
  configured_keys: string[];
  byok_proxy_enabled: boolean;
  byok_supported: boolean;
  required: SecretRequirement[];
}

export interface EnsureRuntimeResult {
  ok: boolean;
  kind: string;
  binary_path: string;
}

/**
 * Fallback light-dismiss helper for environments where `<dialog closedby="any">`
 * is not supported. Checks pointerdown + pointerup outside the dialog rect so
 * text-selection drags that end on the backdrop never close the dialog.
 */
export function bindDialogLightDismiss(
  dialog: HTMLDialogElement | null,
  onClose: () => void,
): (() => void) | undefined {
  if (!dialog) return undefined;
  if ("closedBy" in HTMLDialogElement.prototype) return undefined;

  let pressedOutside = false;
  const isOutside = (event: PointerEvent) => {
    const rect = dialog.getBoundingClientRect();
    return (
      event.clientX < rect.left ||
      event.clientX > rect.right ||
      event.clientY < rect.top ||
      event.clientY > rect.bottom
    );
  };
  const onPointerDown = (event: PointerEvent) => {
    pressedOutside = isOutside(event);
  };
  const onPointerUp = (event: PointerEvent) => {
    if (pressedOutside && isOutside(event)) {
      onClose();
    }
    pressedOutside = false;
  };
  dialog.addEventListener("pointerdown", onPointerDown);
  dialog.addEventListener("pointerup", onPointerUp);
  return () => {
    dialog.removeEventListener("pointerdown", onPointerDown);
    dialog.removeEventListener("pointerup", onPointerUp);
  };
}

// --- M1 Tauri RPC Bridges ---

export async function listTemplates(): Promise<BuiltinTemplateInfo[]> {
  return invoke<BuiltinTemplateInfo[]>("list_templates");
}

export async function importSource(
  payload: ImportSourcePayload,
): Promise<ImportSourceResult> {
  return invoke<ImportSourceResult>("import_source", {
    sourceType: payload.sourceType,
    url: payload.url ?? null,
    path: payload.path ?? null,
    templateId: payload.templateId ?? null,
    name: payload.name ?? null,
  });
}

export async function getOnboardingJob(
  jobId: string,
): Promise<OnboardingJobSnapshot> {
  return invoke<OnboardingJobSnapshot>("get_onboarding_job", { jobId });
}

export async function respondApproval(
  jobId: string,
  approvalId: string,
  decision: ApprovalDecision,
): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("respond_approval", {
    jobId,
    approvalId,
    decision,
  });
}

export async function submitAppSecrets(
  appId: string,
  secrets: Record<string, string>,
  enableByokProxy: boolean,
  jobId?: string,
): Promise<{ ok: boolean; byok_proxy_enabled: boolean }> {
  return invoke<{ ok: boolean; byok_proxy_enabled: boolean }>(
    "submit_app_secrets",
    {
      appId,
      jobId: jobId ?? null,
      secrets,
      enableByokProxy,
    },
  );
}

export async function cancelOnboarding(
  jobId: string,
): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("cancel_onboarding", { jobId });
}

export async function listApps(): Promise<AppRecord[]> {
  return invoke<AppRecord[]>("list_apps");
}

export async function launchApp(
  appId: string,
  openWindow = true,
): Promise<LaunchAppResult> {
  return invoke<LaunchAppResult>("launch_app", { appId, openWindow });
}

export async function stopApp(appId: string): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("stop_app", { appId });
}

export async function getAppLogs(
  appId: string,
  tail?: number,
): Promise<string[]> {
  return invoke<string[]>("get_app_logs", { appId, tail: tail ?? null });
}

export async function getAppSecretStatus(
  appId: string,
): Promise<AppSecretStatus> {
  return invoke<AppSecretStatus>("get_app_secret_status", { appId });
}

export async function revokeByokProxy(
  appId: string,
): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("revoke_byok_proxy", { appId });
}

export async function deleteApp(appId: string): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("delete_app", { appId });
}

export async function ensureRuntime(
  kind: RuntimeKind,
): Promise<EnsureRuntimeResult> {
  return invoke<EnsureRuntimeResult>("ensure_runtime", { kind });
}

export async function listSecretKeys(): Promise<string[]> {
  return invoke<string[]>("list_secret_keys");
}
