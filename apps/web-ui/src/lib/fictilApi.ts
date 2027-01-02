import { invoke, isTauri } from "@tauri-apps/api/core";

export const MAX_FICTIL_ROOT_LEN = 120;

export type FictilRootValidationError =
  | "empty"
  | "non_ascii"
  | "whitespace"
  | "too_long"
  | "not_absolute"
  | "invalid_chars"
  | null;

const WINDOWS_DRIVE_ROOT_RE = /^(?:[A-Za-z]:[\\/]|\\\\\?\\[A-Za-z]:\\)/;
const WINDOWS_INVALID_SEG_CHARS_RE = /[<>:"|?*]/;

export function getFictilRootValidationError(raw: string): FictilRootValidationError {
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
  if (raw.length > MAX_FICTIL_ROOT_LEN) {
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
 * Mirrors `fictil_core::FictilRoot::validate_path`:
 * non-empty absolute Windows drive path, printable pure ASCII without
 * whitespace/control chars, no invalid Windows chars or `..`, length <= 120.
 */
export function isValidAsciiRootPath(raw: string): boolean {
  return getFictilRootValidationError(raw) === null;
}

export type UiLanguage = "auto" | "zh-CN" | "en";

export type MirrorPreset = "global" | "china" | "custom";

export interface MirrorConfig {
  npmRegistry: string | null;
  pypiIndexUrl: string | null;
  uvPythonMirror: string | null;
  githubProxyPrefix: string | null;
}

export type AiProviderKind =
  | "openai_compatible"
  | "anthropic"
  | "gemini"
  | "claude_cli"
  | "codex_cli"
  | "gemini_cli";

export type CliAuthStatus = "authenticated" | "unauthenticated" | "unknown";

export function isLocalCliProtocol(protocol: AiProviderKind): boolean {
  return (
    protocol === "claude_cli" ||
    protocol === "codex_cli" ||
    protocol === "gemini_cli"
  );
}

export type AiRetryPolicy = "default_transient" | "none" | "aggressive";

export interface AiModelInputs {
  text: boolean;
  image: boolean;
}

export interface AiReasoningLevelOption {
  level: string;
  apiValue: string;
}

export interface AiModelEntry {
  id: string;
  displayName: string;
  contextWindow: number | null;
  maxOutputTokens: number | null;
  inputs: AiModelInputs;
  reasoningEnabled: boolean;
  reasoningLevels: AiReasoningLevelOption[];
}

export interface AiProviderProfile {
  id: string;
  displayName: string;
  protocol: AiProviderKind;
  baseUrl: string | null;
  cliPath?: string | null;
  secretKeyName: string;
  retryPolicy: AiRetryPolicy;
  templateId: string | null;
  models: AiModelEntry[];
}

export interface AiConfig {
  provider: AiProviderKind;
  model: string;
  baseUrl: string | null;
  activeProviderId?: string;
  activeModelId?: string;
  activeReasoningLevel?: string | null;
  providers?: AiProviderProfile[];
}

export interface NormalizedAiConfig {
  provider: AiProviderKind;
  model: string;
  baseUrl: string | null;
  activeProviderId: string;
  activeModelId: string;
  activeReasoningLevel: string | null;
  providers: AiProviderProfile[];
}

export interface FetchedModelInfo {
  id: string;
  displayName: string;
}

export interface FetchProviderModelsParams {
  protocol: AiProviderKind;
  baseUrl?: string | null;
  cliPath?: string | null;
  secretKeyName?: string | null;
  apiKeyOverride?: string | null;
}

export interface LocalCliStatus {
  protocol: AiProviderKind;
  command: string;
  displayName: string;
  installed: boolean;
  executablePath: string | null;
  version: string | null;
  authStatus: CliAuthStatus;
  authDetail: string | null;
  loginCommand: string;
  suggestedModels: FetchedModelInfo[];
}

export const AI_PROVIDER_SECRET_KEYS: Record<AiProviderKind, string> = {
  openai_compatible: "OPENAI_API_KEY",
  anthropic: "ANTHROPIC_API_KEY",
  gemini: "GEMINI_API_KEY",
  claude_cli: "CLAUDE_CLI_AUTH",
  codex_cli: "CODEX_CLI_AUTH",
  gemini_cli: "GEMINI_CLI_AUTH",
};

export const AI_PROVIDER_DEFAULT_MODELS: Record<AiProviderKind, string> = {
  openai_compatible: "gpt-4o-mini",
  anthropic: "claude-sonnet-4-5",
  gemini: "gemini-2.5-flash",
  claude_cli: "default",
  codex_cli: "default",
  gemini_cli: "default",
};

export const AI_PROVIDER_DEFAULT_BASE_URLS: Record<AiProviderKind, string> = {
  openai_compatible: "https://api.openai.com/v1",
  anthropic: "https://api.anthropic.com",
  gemini: "https://generativelanguage.googleapis.com",
  claude_cli: "",
  codex_cli: "",
  gemini_cli: "",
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

export type ThemeMode = "wallpaper_dynamic" | "warm_clay";

export type UpdateChannel = "stable" | "preview";

export type UpdateStatusKind =
  | "idle"
  | "checking"
  | "up_to_date"
  | "available"
  | "downloading"
  | "ready_to_install"
  | "error";

export type ChecksumStatus = "verified" | "unavailable";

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
  downloadDir: string | null;
  themeMode: ThemeMode;
  pillEnabled: boolean;
  pillAutoHide: boolean;
  pillHotkey: string;
  autostartEnabled: boolean;
  autoTileCompanion: boolean;
  autoUpdateEnabled?: boolean;
  updateChannel?: UpdateChannel;
  skippedUpdateVersion?: string | null;
  advancedDeveloperMode?: boolean;
}

export interface DaemonStatus {
  pid: number;
  gateway_port: number;
  pac_url: string;
  fictil_root: string | null;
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

export interface FictilRootValidationResult {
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
    "https://registry.npmmirror.com/-/binary/python-build-standalone/",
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

export async function suggestFictilRoot(): Promise<string | null> {
  return invoke<string | null>("suggest_fictil_root");
}

export async function validateFictilRoot(
  path: string,
): Promise<FictilRootValidationResult> {
  return invoke<FictilRootValidationResult>("validate_fictil_root", { path });
}

export async function configureFictilRoot(path: string): Promise<DaemonStatus> {
  return invoke<DaemonStatus>("configure_fictil_root", { path });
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
  is_widget?: boolean;
}

export type RecipeCategory =
  | "frontend_tool"
  | "local_fullstack"
  | "ai_web"
  | "python_gui";

export interface CuratedRecipeInfo {
  id: string;
  name_zh: string;
  name_en: string;
  description_zh: string;
  description_en: string;
  category: RecipeCategory;
  kind: AppKind;
  stack: string[];
  license: string;
  repo_url: string;
  requires_secrets: boolean;
  supports_byok_proxy: boolean;
  supports_static_build: boolean;
}

export function filterRecipesByCategory(
  recipes: readonly CuratedRecipeInfo[],
  category: RecipeCategory | "all",
): CuratedRecipeInfo[] {
  if (category === "all") {
    return [...recipes];
  }
  return recipes.filter((recipe) => recipe.category === category);
}

export type ImportSourceType =
  | "recipe"
  | "git"
  | "local_dir"
  | "zip"
  | "portable_exe"
  | "fictil_package"
  | "template";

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
  | "invalid_path_chars"
  | "not_zip"
  | "not_exe"
  | "not_fictil_package"
  | "empty_template"
  | "empty_recipe"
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
 * Mirrors `fictil_agent::importer::validate_git_url` and source path checks
 * so invalid inputs fail fast with accessible bilingual feedback.
 */
export function validateImportSource(
  sourceType: ImportSourceType,
  rawValue: string,
): ImportValidationError {
  const trimmed = rawValue.trim();

  if (sourceType === "recipe") {
    return trimmed.length === 0 ? "empty_recipe" : null;
  }

  if (sourceType === "template") {
    return trimmed.length === 0 ? "empty_template" : null;
  }

  if (sourceType === "local_dir") {
    if (trimmed.length === 0) return "empty_path";
    if (hasControlChars(trimmed)) return "path_nul_or_control";
    const driveMatch = WINDOWS_DRIVE_ROOT_RE.exec(trimmed);
    const segPart = driveMatch ? trimmed.slice(driveMatch[0].length) : trimmed;
    if (WINDOWS_INVALID_SEG_CHARS_RE.test(segPart)) return "invalid_path_chars";
    return null;
  }

  if (sourceType === "zip") {
    if (trimmed.length === 0) return "empty_path";
    if (hasControlChars(trimmed)) return "path_nul_or_control";
    const driveMatch = WINDOWS_DRIVE_ROOT_RE.exec(trimmed);
    const segPart = driveMatch ? trimmed.slice(driveMatch[0].length) : trimmed;
    if (WINDOWS_INVALID_SEG_CHARS_RE.test(segPart)) return "invalid_path_chars";
    if (!trimmed.toLowerCase().endsWith(".zip")) return "not_zip";
    return null;
  }

  if (sourceType === "portable_exe") {
    if (trimmed.length === 0) return "empty_path";
    if (hasControlChars(trimmed)) return "path_nul_or_control";
    const driveMatch = WINDOWS_DRIVE_ROOT_RE.exec(trimmed);
    const segPart = driveMatch ? trimmed.slice(driveMatch[0].length) : trimmed;
    if (WINDOWS_INVALID_SEG_CHARS_RE.test(segPart)) return "invalid_path_chars";
    if (!trimmed.toLowerCase().endsWith(".exe")) return "not_exe";
    return null;
  }

  if (sourceType === "fictil_package") {
    if (trimmed.length === 0) return "empty_path";
    if (hasControlChars(trimmed)) return "path_nul_or_control";
    const driveMatch = WINDOWS_DRIVE_ROOT_RE.exec(trimmed);
    const segPart = driveMatch ? trimmed.slice(driveMatch[0].length) : trimmed;
    if (WINDOWS_INVALID_SEG_CHARS_RE.test(segPart)) return "invalid_path_chars";
    if (!trimmed.toLowerCase().endsWith(".fictil")) return "not_fictil_package";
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

export type SupportTier =
  | "tier_1"
  | "tier_1_5"
  | "tier_2_compiled"
  | "tier_2_portable_exe";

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
  required_toolchains?: string[];
}

export type OnboardingTrustMode = "strict" | "standard" | "trusted";

export interface PreInstallPlan {
  appId: string;
  appName: string;
  sourceType: string;
  workspaceBytes: number;
  hasExistingManifest: boolean;
  requiredToolchains: string[];
  recommendedMode: OnboardingTrustMode;
  reasonZh: string;
  reasonEn: string;
  scanReport: ScanReport;
  securityAudit?: SecurityAuditReport | null;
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
  allow_trust_session?: boolean;
}

export type ApprovalDecision =
  | "allow_once"
  | "trust_session"
  | "upgrade_to_trusted"
  | "deny";

export type OnboardingPhase =
  | { phase: "importing" }
  | { phase: "scanning" }
  | { phase: "awaiting_install_plan" }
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

export type DepItemState = "pending" | "downloading" | "installed";

export interface DepItemProgress {
  name: string;
  version?: string;
  state: DepItemState;
}

export interface DepProgressSnapshot {
  manager: string;
  active_command: string;
  step_index: number;
  total_steps: number;
  declared_total: number;
  resolved: number;
  reused: number;
  downloaded: number;
  added: number;
  done: boolean;
  active_item?: string;
  packages: DepItemProgress[];
}

export interface OnboardingJobSnapshot {
  job_id: string;
  app_id: string;
  phase: OnboardingPhase;
  logs: string[];
  compatibility?: ScanReport;
  security_audit?: SecurityAuditReport;
  pending_install_plan?: PreInstallPlan;
  trust_mode?: OnboardingTrustMode;
  pending_approval?: ApprovalRequest;
  pending_secrets?: SecretRequirement[];
  dep_progress?: DepProgressSnapshot;
  error?: string;
  origin?: string;
}

export interface ImportInstallPlanOptions {
  awaitInstallPlan?: boolean;
  trustMode?: OnboardingTrustMode;
}

export type ImportSourcePayload = (
  | { sourceType: "git"; url: string; name?: string }
  | { sourceType: "local_dir"; path: string; name?: string }
  | { sourceType: "zip"; path: string; name?: string }
  | {
      sourceType: "portable_exe";
      path: string;
      wrapCliWithWebShell?: boolean;
      name?: string;
    }
  | { sourceType: "fictil_package"; path: string; name?: string }
  | { sourceType: "template"; templateId: string; name?: string }
  | { sourceType: "recipe"; recipeId: string; name?: string }
) &
  ImportInstallPlanOptions;

export interface ImportSourceResult {
  job_id: string;
  app_id: string;
  immediate?: boolean;
}

export interface LaunchAppResult {
  app_id: string;
  kind: AppKind;
  origin?: string;
  runner_pid?: number;
  root_pid: number;
  serve_mode?: ServeMode;
  surface?: string;
  widget_focused?: boolean;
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

export async function listRecipes(): Promise<CuratedRecipeInfo[]> {
  return invoke<CuratedRecipeInfo[]>("list_recipes");
}

export async function importSource(
  payload: ImportSourcePayload,
): Promise<ImportSourceResult> {
  const shouldAwaitPlan =
    payload.sourceType === "portable_exe"
      ? false
      : (payload.awaitInstallPlan ?? !payload.trustMode);
  return invoke<ImportSourceResult>("import_source", {
    sourceType: payload.sourceType,
    url: payload.sourceType === "git" ? payload.url : null,
    path:
      payload.sourceType === "local_dir" ||
      payload.sourceType === "zip" ||
      payload.sourceType === "portable_exe" ||
      payload.sourceType === "fictil_package"
        ? payload.path
        : null,
    templateId: payload.sourceType === "template" ? payload.templateId : null,
    recipeId: payload.sourceType === "recipe" ? payload.recipeId : null,
    name: payload.name ?? null,
    wrapCliWithWebShell:
      payload.sourceType === "portable_exe"
        ? (payload.wrapCliWithWebShell ?? false)
        : null,
    awaitInstallPlan: shouldAwaitPlan,
    trustMode: payload.trustMode ?? null,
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

export async function submitInstallPlan(
  jobId: string,
  mode: OnboardingTrustMode,
): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("submit_install_plan", {
    jobId,
    mode,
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

export async function retryOnboarding(
  appId: string,
  options?: ImportInstallPlanOptions,
): Promise<ImportSourceResult> {
  const shouldAwaitPlan = options?.awaitInstallPlan ?? !options?.trustMode;
  return invoke<ImportSourceResult>("retry_onboarding", {
    appId,
    awaitInstallPlan: shouldAwaitPlan,
    trustMode: options?.trustMode ?? null,
  });
}

export async function listApps(): Promise<AppRecord[]> {
  return invoke<AppRecord[]>("list_apps");
}

export async function launchApp(
  appId: string,
  openWindow = true,
  switchToWindow = false,
): Promise<LaunchAppResult> {
  return invoke<LaunchAppResult>("launch_app", {
    appId,
    openWindow,
    switchToWindow: switchToWindow ? true : null,
  });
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

export async function listSecretHints(): Promise<Record<string, string>> {
  return invoke<Record<string, string>>("list_secret_hints");
}

export async function deleteSecret(key: string): Promise<void> {
  await invoke("delete_secret", { key });
}

export async function fetchProviderModels(
  params: FetchProviderModelsParams,
): Promise<FetchedModelInfo[]> {
  const payload: Record<string, unknown> = {
    protocol: params.protocol,
    baseUrl: params.baseUrl ?? null,
    secretKeyName: params.secretKeyName ?? null,
    apiKeyOverride: params.apiKeyOverride ?? null,
  };
  const trimmedCliPath = params.cliPath?.trim();
  if (trimmedCliPath) {
    payload.cliPath = trimmedCliPath;
  }
  return invoke<FetchedModelInfo[]>("fetch_provider_models", payload);
}

export async function detectLocalClis(
  customPaths?: Partial<Record<AiProviderKind, string>>,
): Promise<LocalCliStatus[]> {
  const cleaned: Record<string, string> = {};
  if (customPaths) {
    for (const [k, v] of Object.entries(customPaths)) {
      if (typeof v === "string" && v.trim().length > 0) {
        cleaned[k] = v.trim();
      }
    }
  }
  return invoke<LocalCliStatus[]>("detect_local_clis", {
    customPaths: Object.keys(cleaned).length > 0 ? cleaned : null,
  });
}

export async function pickFolder(
  initialDir?: string | null,
): Promise<string | null> {
  return invoke<string | null>("pick_folder", {
    initialDir: initialDir ?? null,
  });
}

// --- M2 Types, Pure Helpers & Tauri RPC Bridges ---

export type DockSide = "right" | "left" | "float_right";
export type ServeMode = "static_dist" | "dev_server" | "native_gui";

export interface CompanionWindowState {
  open: boolean;
  app_id: string | null;
  pinned: boolean;
  dock_side: DockSide | null;
  auto_tiled?: boolean;
}

export type ScreenshotSource =
  | "webview2"
  | "windows_graphics_capture"
  | "print_window_fallback";

export interface ScreenshotCaptureResult {
  png_base64: string;
  width: number;
  height: number;
  source: ScreenshotSource;
}

export interface ElementRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface PickedElementInfo {
  selector: string;
  tag_name: string;
  text: string;
  rect: ElementRect;
  computed_style: Record<string, string>;
  framework_hint: string | null;
  page_url: string | null;
}

export type BrowserErrorKind =
  | "console_error"
  | "runtime_error"
  | "unhandled_rejection"
  | "network_error";

export interface BrowserErrorEntry {
  kind: BrowserErrorKind;
  message: string;
  source: string | null;
  status: number | null;
  timestamp_ms: number;
}

// camelCase per fictil-snapshot #[serde(rename_all = "camelCase")]
export interface SnapshotInfo {
  rev: string;
  shortRev: string;
  summary: string;
  timestamp: string;
  tags: string[];
  hasDataBackup: boolean;
}

export interface DataBackupResult {
  created: boolean;
  rev: string;
  backupDir: string;
  totalBytes: number;
  fileCount: number;
  skippedReason: string | null;
}

export interface RollbackReport {
  targetRev: string;
  safetyRev: string | null;
  removedPaths: string[];
  restoredData: boolean;
  restoredBackupDir: string | null;
}

export type RebuildOutcome =
  | { status: "switched_to_static"; dist_dir: string }
  | { status: "fallback_to_dev"; error: string }
  | { status: "not_applicable" };

export interface RollbackAppResult {
  report: RollbackReport;
  deps_synced: boolean;
  relaunched: boolean;
  rebuild_warning: string | null;
}

export type CompanionStatus =
  | "idle"
  | "running"
  | "awaiting_approval"
  | "rebuilding"
  | "error";

export interface CompanionChatMessage {
  id: string;
  role: string;
  text: string;
  picked_element?: PickedElementInfo | null;
  has_screenshot: boolean;
  timestamp_ms: number;
}

export interface ToolActivityEntry {
  tool_name: string;
  summary: string;
  is_error: boolean;
  timestamp_ms: number;
}

export interface CompanionSessionSnapshot {
  app_id: string;
  app_name: string;
  kind: AppKind;
  serve_mode: ServeMode;
  status: CompanionStatus;
  messages: CompanionChatMessage[];
  streaming_text: string;
  tool_activities: ToolActivityEntry[];
  pending_approval: ApprovalRequest | null;
  picked_element: PickedElementInfo | null;
  browser_errors: BrowserErrorEntry[];
  last_backup: DataBackupResult | null;
  last_snapshot: SnapshotInfo | null;
  rebuild_warning: string | null;
  error: string | null;
  has_uncommitted_edits: boolean;
}

export interface Point {
  x: number;
  y: number;
}

export interface RectBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface CompanionRouteParams {
  appId: string | null;
  standalone: boolean;
}

const MIN_ANNOTATION_BOX_PX = 4;
const SAFE_APP_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]*$/;
const PNG_DATA_URL_PREFIX_RE = /^data:image\/png;base64,/i;

export function parseCompanionParams(search: string): CompanionRouteParams {
  const normalized = search.startsWith("?") ? search.slice(1) : search;
  const params = new URLSearchParams(normalized);
  const rawAppId = params.get("appId")?.trim() ?? "";
  const appId =
    rawAppId.length > 0 && SAFE_APP_ID_RE.test(rawAppId) ? rawAppId : null;
  const standaloneRaw = params.get("standalone")?.trim().toLowerCase() ?? "";
  const standalone = standaloneRaw === "1" || standaloneRaw === "true";
  return { appId, standalone };
}

export function normalizeAnnotationBox(
  start: Point,
  end: Point,
  bounds?: { width: number; height: number },
): RectBox | null {
  if (
    !Number.isFinite(start.x) ||
    !Number.isFinite(start.y) ||
    !Number.isFinite(end.x) ||
    !Number.isFinite(end.y)
  ) {
    return null;
  }
  let sx = start.x;
  let sy = start.y;
  let ex = end.x;
  let ey = end.y;
  if (bounds) {
    if (
      !Number.isFinite(bounds.width) ||
      !Number.isFinite(bounds.height) ||
      bounds.width <= 0 ||
      bounds.height <= 0
    ) {
      return null;
    }
    sx = Math.min(Math.max(sx, 0), bounds.width);
    ex = Math.min(Math.max(ex, 0), bounds.width);
    sy = Math.min(Math.max(sy, 0), bounds.height);
    ey = Math.min(Math.max(ey, 0), bounds.height);
  }
  const x = Math.min(sx, ex);
  const y = Math.min(sy, ey);
  const width = Math.abs(ex - sx);
  const height = Math.abs(ey - sy);
  if (width < MIN_ANNOTATION_BOX_PX || height < MIN_ANNOTATION_BOX_PX) {
    return null;
  }
  return { x, y, width, height };
}

export function stripDataUrlPrefix(dataUrl: string): string {
  const trimmed = dataUrl.trim();
  return trimmed.replace(PNG_DATA_URL_PREFIX_RE, "");
}

/**
 * Formats a picked element into a safe plain-text summary suitable for JSX text nodes.
 * Preserves HTML/script characters verbatim without interpreting or silently stripping them.
 */
export function formatPickedElementSummary(
  el: PickedElementInfo,
  maxTextLen = 40,
): string {
  const tag = el.tag_name.replace(/\s+/g, " ").trim();
  const selector = el.selector.replace(/\s+/g, " ").trim();
  const label =
    selector.length === 0
      ? tag
      : tag.length === 0 ||
          selector.toLowerCase().startsWith(tag.toLowerCase())
        ? selector
        : `${tag} ${selector}`;
  const rawText = el.text.replace(/\s+/g, " ").trim();
  if (!rawText) {
    return label;
  }
  const truncated =
    rawText.length > maxTextLen
      ? maxTextLen <= 1
        ? "…"
        : `${rawText.slice(0, maxTextLen - 1)}…`
      : rawText;
  return `${label} · "${truncated}"`;
}

export interface SendCompanionMessagePayload {
  appId: string;
  prompt: string;
  screenshotPngBase64?: string | null;
  pickedElement?: PickedElementInfo | null;
  includeLogs?: boolean;
}

export async function openCompanionWindow(
  appId: string,
): Promise<CompanionWindowState> {
  return invoke<CompanionWindowState>("open_companion_window", { appId });
}

export async function closeCompanionWindow(): Promise<{
  ok: boolean;
  rebuild?: RebuildOutcome;
}> {
  return invoke<{ ok: boolean; rebuild?: RebuildOutcome }>(
    "close_companion_window",
  );
}

export async function setCompanionPinned(
  pinned: boolean,
): Promise<CompanionWindowState> {
  return invoke<CompanionWindowState>("set_companion_pinned", { pinned });
}

export async function getCompanionWindowState(): Promise<CompanionWindowState> {
  return invoke<CompanionWindowState>("get_companion_window_state");
}

export async function captureAppScreenshot(
  appId: string,
): Promise<ScreenshotCaptureResult> {
  return invoke<ScreenshotCaptureResult>("capture_app_screenshot", { appId });
}

export async function setElementPickMode(
  appId: string,
  enabled: boolean,
): Promise<{ ok: boolean; supported: boolean }> {
  return invoke<{ ok: boolean; supported: boolean }>("set_element_pick_mode", {
    appId,
    enabled,
  });
}

export async function getAppBrowserErrors(
  appId: string,
  clear = false,
): Promise<BrowserErrorEntry[]> {
  const res = await invoke<{ errors: BrowserErrorEntry[] }>(
    "get_app_browser_errors",
    { appId, clear },
  );
  return Array.isArray(res?.errors) ? res.errors : [];
}

export async function getCompanionSession(
  appId: string,
): Promise<CompanionSessionSnapshot> {
  return invoke<CompanionSessionSnapshot>("get_companion_session", { appId });
}

export async function sendCompanionMessage(
  payload: SendCompanionMessagePayload,
): Promise<{ turn_id: string }> {
  return invoke<{ turn_id: string }>("send_companion_message", {
    appId: payload.appId,
    prompt: payload.prompt,
    screenshotPngBase64: payload.screenshotPngBase64 ?? null,
    pickedElement: payload.pickedElement ?? null,
    includeLogs: payload.includeLogs ?? true,
  });
}

export async function respondCompanionApproval(
  appId: string,
  approvalId: string,
  decision: ApprovalDecision,
): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("respond_companion_approval", {
    appId,
    approvalId,
    decision,
  });
}

export async function cancelCompanionTurn(
  appId: string,
): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("cancel_companion_turn", { appId });
}

export async function triggerAppRebuild(appId: string): Promise<RebuildOutcome> {
  return invoke<RebuildOutcome>("trigger_app_rebuild", { appId });
}

export async function listAppSnapshots(appId: string): Promise<SnapshotInfo[]> {
  const res = await invoke<{ snapshots: SnapshotInfo[] }>(
    "list_app_snapshots",
    { appId },
  );
  return Array.isArray(res?.snapshots) ? res.snapshots : [];
}

export async function rollbackAppSnapshot(
  appId: string,
  targetRev: string,
  restoreData: boolean,
): Promise<RollbackAppResult> {
  return invoke<RollbackAppResult>("rollback_app_snapshot", {
    appId,
    targetRev,
    restoreData,
  });
}

// --- M3 Types, Pure Helpers & Tauri RPC Bridges ---

export type IconSource =
  | "extracted_ico"
  | "converted_png"
  | "generated_fallback";

export interface InstallAppOptions {
  createDesktopShortcut?: boolean;
  createStartMenuShortcut?: boolean;
}

export interface InstallAppResult {
  app: AppRecord;
  installed_tag: string;
  tag_created: boolean;
  icon_path: string;
  icon_source: IconSource;
  shortcut_paths: string[];
  static_built: boolean;
}

export interface UpdateShortcutsResult {
  app: AppRecord;
  shortcut_paths: string[];
  removed_shortcuts: string[];
}

export interface UninstallAppResult {
  ok: boolean;
  app_id: string;
  removed_shortcuts: string[];
  reclaimed_bytes: number;
}

export interface AppStorageEntry {
  app_id: string;
  total_bytes: number;
  temp_bytes: number;
}

export interface StorageBreakdown {
  total_bytes: number;
  pnpm_store_bytes: number;
  uv_cache_bytes: number;
  uv_python_bytes: number;
  runtimes_bytes: number;
  sandboxes_total_bytes: number;
  temp_bytes: number;
  per_app_bytes: AppStorageEntry[];
}

export interface DiskSaverReport {
  reclaimed_bytes: number;
  before_bytes: number;
  after_bytes: number;
  pnpm_pruned: boolean;
  uv_pruned: boolean;
  temp_cleaned_bytes: number;
  warnings: string[];
}

export interface StorageCategoryBytes {
  pnpm_store_bytes: number;
  uv_cache_bytes: number;
  uv_python_bytes: number;
  runtimes_bytes: number;
  sandboxes_total_bytes: number;
  temp_bytes: number;
}

/**
 * Derives non-overlapping storage category byte counts for UI breakdown displays.
 * `fictil-host::inspect_storage_usage` counts each app's `temp/` inside both
 * `sandboxes_total_bytes` and `temp_bytes`, so per-app temp is subtracted from sandboxes.
 */
export function computeStorageCategoryBytes(
  usage: StorageBreakdown,
): StorageCategoryBytes {
  const safe = (value: number) =>
    Number.isFinite(value) && value > 0 ? value : 0;
  const perAppTempTotal = usage.per_app_bytes.reduce(
    (sum, entry) => sum + safe(entry.temp_bytes),
    0,
  );
  return {
    pnpm_store_bytes: safe(usage.pnpm_store_bytes),
    uv_cache_bytes: safe(usage.uv_cache_bytes),
    uv_python_bytes: safe(usage.uv_python_bytes),
    runtimes_bytes: safe(usage.runtimes_bytes),
    sandboxes_total_bytes: Math.max(
      0,
      safe(usage.sandboxes_total_bytes) - perAppTempTotal,
    ),
    temp_bytes: safe(usage.temp_bytes),
  };
}

export interface ShortcutPresence {
  hasDesktop: boolean;
  hasStartMenu: boolean;
}

const BYTE_UNITS = ["B", "KB", "MB", "GB", "TB"] as const;
const START_MENU_DIR_RE = /(?:^|\/)(?:start[ _-]?menu|programs\/fictil)(?:\/|$)/;
const DESKTOP_DIR_RE = /(?:^|\/)desktop(?:\/|$)/;

/**
 * Deterministically formats a byte count into a human-readable binary unit string
 * (e.g. `0 B`, `512 B`, `1.5 KB`, `42.3 MB`, `1.25 GB`). Negative or non-finite values
 * normalize to `0 B`.
 */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return "0 B";
  }
  if (bytes < 1024) {
    const rounded = Math.round(bytes);
    return rounded < 1024 ? `${rounded} B` : "1 KB";
  }
  let value = bytes;
  let unitIdx = 0;
  while (unitIdx < BYTE_UNITS.length - 1 && value >= 1024) {
    value /= 1024;
    unitIdx += 1;
  }
  let formatted = Number(value.toFixed(2));
  if (formatted >= 1024 && unitIdx < BYTE_UNITS.length - 1) {
    value /= 1024;
    unitIdx += 1;
    formatted = Number(value.toFixed(2));
  }
  return `${formatted} ${BYTE_UNITS[unitIdx]}`;
}

/**
 * Detects whether an app's recorded `.lnk` shortcut paths cover the per-user
 * Desktop and Start Menu folders, including custom test roots.
 */
export function detectShortcutPresence(
  shortcutPaths: readonly string[],
): ShortcutPresence {
  let hasDesktop = false;
  let hasStartMenu = false;

  for (const raw of shortcutPaths) {
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const normalized = trimmed.replace(/\\/g, "/").toLowerCase();
    const lastSlash = normalized.lastIndexOf("/");
    const dir = lastSlash === -1 ? normalized : normalized.slice(0, lastSlash);
    const baseDir = dir.slice(dir.lastIndexOf("/") + 1);

    // Check Start Menu first so a user profile folder containing "Desktop" never misclassifies.
    if (
      START_MENU_DIR_RE.test(dir) ||
      baseDir.includes("startmenu") ||
      baseDir.includes("start menu") ||
      baseDir.includes("start-menu") ||
      baseDir.includes("start_menu") ||
      baseDir === "programs"
    ) {
      hasStartMenu = true;
    } else if (DESKTOP_DIR_RE.test(dir) || baseDir.includes("desktop")) {
      hasDesktop = true;
    }
  }

  return { hasDesktop, hasStartMenu };
}

export async function installApp(
  appId: string,
  options: InstallAppOptions = {},
): Promise<InstallAppResult> {
  return invoke<InstallAppResult>("install_app", {
    appId,
    createDesktopShortcut: options.createDesktopShortcut ?? true,
    createStartMenuShortcut: options.createStartMenuShortcut ?? true,
  });
}

export async function updateAppShortcuts(
  appId: string,
  createDesktopShortcut: boolean,
  createStartMenuShortcut: boolean,
): Promise<UpdateShortcutsResult> {
  return invoke<UpdateShortcutsResult>("update_app_shortcuts", {
    appId,
    createDesktopShortcut,
    createStartMenuShortcut,
  });
}

export async function uninstallApp(appId: string): Promise<UninstallAppResult> {
  return invoke<UninstallAppResult>("uninstall_app", { appId });
}

export async function getStorageUsage(): Promise<StorageBreakdown> {
  return invoke<StorageBreakdown>("get_storage_usage");
}

export async function runDiskSaver(): Promise<DiskSaverReport> {
  return invoke<DiskSaverReport>("run_disk_saver");
}

// --- M5 Theme, Fictil Pill, Autostart & Lifecycle Types and RPC Bridges ---

export type ThemeTokenSource =
  | "wallpaper"
  | "dwm_accent"
  | "warm_clay_fallback";

// camelCase per fictil-window::wallpaper_theme #[serde(rename_all = "camelCase")]
export interface WallpaperThemeTokens {
  source: ThemeTokenSource;
  accentLight: string;
  accentDark: string;
  accentHoverLight: string;
  accentHoverDark: string;
  accentSoftLight: string;
  accentSoftDark: string;
  accentInkLight: string;
  accentInkDark: string;
  glassTintLight: string;
  glassTintDark: string;
  borderTintLight: string;
  borderTintDark: string;
  sampledRgb: [number, number, number] | null;
}

export interface ThemeTokensResponse {
  mode: ThemeMode;
  tokens: WallpaperThemeTokens;
}

export type WindowsBackdropSupport = "win11_backdrop" | "win10_fallback";

export interface PillStateSnapshot {
  visible: boolean;
  expanded: boolean;
  auto_hide: boolean;
  edge_collapsed: boolean;
  fullscreen_hidden: boolean;
  hotkey: string;
  hotkey_registered: boolean;
  backdrop_support: WindowsBackdropSupport;
}

export type WidgetLayer = "desktop" | "top";

export interface WidgetSummary {
  app_id: string;
  app_name: string;
  app_state: AppState;
  enabled: boolean;
  active: boolean;
  x: number | null;
  y: number | null;
  width: number;
  height: number;
  min_width: number;
  min_height: number;
  monitor_id: string | null;
  layer: WidgetLayer;
  locked: boolean;
  opacity: number;
  transparent: boolean;
  requires_backend: boolean;
  has_static_build: boolean;
  declared_widget: boolean;
}

export interface UpdateWidgetLayoutParams {
  appId: string;
  x?: number | null;
  y?: number | null;
  width?: number | null;
  height?: number | null;
  monitorId?: string | null;
  opacity?: number | null;
}

export interface PillAppEntry {
  id: string;
  name: string;
  state: AppState;
  kind: AppKind;
  running: boolean;
  widget_active?: boolean;
  widget_layer?: WidgetLayer | null;
  requires_backend?: boolean;
  icon_data_url: string | null;
}

export interface PillPendingApproval {
  source: "onboarding" | "companion" | "studio_assistant";
  app_id: string;
  job_id: string | null;
  approval: ApprovalRequest;
}

export interface PillSummary {
  fictil_root: string | null;
  apps: PillAppEntry[];
  active_jobs: OnboardingJobSnapshot[];
  pending_approvals: PillPendingApproval[];
  running_count: number;
  pending_approval_count: number;
  theme_mode: ThemeMode;
  pill_enabled: boolean;
  pill_auto_hide: boolean;
}

export type StudioAction = "open-recipes" | "open-import" | "open-settings";

export async function getThemeTokens(): Promise<ThemeTokensResponse> {
  return invoke<ThemeTokensResponse>("get_theme_tokens");
}

export async function refreshWallpaperTheme(): Promise<ThemeTokensResponse> {
  return invoke<ThemeTokensResponse>("refresh_wallpaper_theme");
}

export async function getPillSummary(options?: {
  allowSpawn?: boolean;
}): Promise<PillSummary> {
  return invoke<PillSummary>("get_pill_summary", {
    allowSpawn: options?.allowSpawn ?? true,
  });
}

export async function getPillState(): Promise<PillStateSnapshot> {
  return invoke<PillStateSnapshot>("get_pill_state");
}

export async function setPillExpanded(
  expanded: boolean,
): Promise<PillStateSnapshot> {
  return invoke<PillStateSnapshot>("set_pill_expanded", { expanded });
}

export async function setPillHoverReveal(
  revealed: boolean,
): Promise<PillStateSnapshot> {
  return invoke<PillStateSnapshot>("set_pill_hover_reveal", { revealed });
}

export async function showStudioWindow(
  action: StudioAction | null,
): Promise<void> {
  return invoke<void>("show_studio_window", { action });
}

export async function takePendingStudioAction(): Promise<string | null> {
  return invoke<string | null>("take_pending_studio_action");
}

export async function hidePillWindow(): Promise<PillStateSnapshot> {
  return invoke<PillStateSnapshot>("hide_pill_window");
}

export async function setAutostart(enabled: boolean): Promise<Settings> {
  return invoke<Settings>("set_autostart", { enabled });
}

export async function quitApp(): Promise<void> {
  return invoke<void>("quit_app");
}

// --- Studio Home AI Assistant Types & RPC Bridges ---

export type StudioAssistantStatus =
  | "idle"
  | "running"
  | "awaiting_approval"
  | "error";

export interface StudioAssistantMessage {
  id: string;
  role: "user" | "assistant";
  text: string;
  focused_app_id?: string | null;
  focused_app_name?: string | null;
  timestamp_ms: number;
}

export interface StudioToolActivityEntry {
  tool_name: string;
  target_app_id?: string | null;
  summary: string;
  is_error: boolean;
  timestamp_ms: number;
}

export interface StudioStartedJobRef {
  app_id: string;
  job_id: string;
}

export interface StudioAppSnapshotRef {
  app_id: string;
  snapshot: SnapshotInfo;
}

export interface StudioAssistantSessionSnapshot {
  status: StudioAssistantStatus;
  focused_app_id: string | null;
  messages: StudioAssistantMessage[];
  streaming_text: string;
  tool_activities: StudioToolActivityEntry[];
  pending_approval: ApprovalRequest | null;
  last_snapshots: StudioAppSnapshotRef[];
  state_mutation_seq: number;
  last_started_job: StudioStartedJobRef | null;
  error: string | null;
}

export interface SendStudioAssistantMessagePayload {
  prompt: string;
  focusedAppId?: string | null;
  attachDiagnostics?: boolean;
  uiLanguage?: "zh-CN" | "en" | string | null;
}

export async function getStudioAssistantSession(): Promise<StudioAssistantSessionSnapshot> {
  return invoke<StudioAssistantSessionSnapshot>(
    "get_studio_assistant_session",
  );
}

export async function sendStudioAssistantMessage(
  payload: SendStudioAssistantMessagePayload,
): Promise<StudioAssistantSessionSnapshot> {
  return invoke<StudioAssistantSessionSnapshot>(
    "send_studio_assistant_message",
    {
      prompt: payload.prompt,
      focusedAppId: payload.focusedAppId ?? null,
      attachDiagnostics: payload.attachDiagnostics ?? false,
      uiLanguage: payload.uiLanguage ?? null,
    },
  );
}

export async function respondStudioAssistantApproval(
  approvalId: string,
  decision: ApprovalDecision,
): Promise<{ ok: boolean }> {
  return invoke<{ ok: boolean }>("respond_studio_assistant_approval", {
    approvalId,
    decision,
  });
}

export async function cancelStudioAssistantTurn(): Promise<StudioAssistantSessionSnapshot> {
  return invoke<StudioAssistantSessionSnapshot>("cancel_studio_assistant_turn");
}

export async function resetStudioAssistantSession(
  focusedAppId?: string | null,
): Promise<StudioAssistantSessionSnapshot> {
  return invoke<StudioAssistantSessionSnapshot>(
    "reset_studio_assistant_session",
    {
      focusedAppId: focusedAppId ?? null,
    },
  );
}

// --- About & Auto-Update Types & RPC Bridges ---

export interface AppMeta {
  appName: string;
  version: string;
  buildArch: string;
  osPlatform: string;
  license: string;
  repoUrl: string;
  releasesUrl: string;
  issuesUrl: string;
  licenseUrl: string;
}

export interface UpdateInstallerAssetInfo {
  name: string;
  sizeBytes: number;
  hasChecksumAnchor: boolean;
}

export interface UpdateReleaseInfo {
  version: string;
  tagName: string;
  name: string;
  notes: string;
  publishedAt: string | null;
  htmlUrl: string;
  isPrerelease: boolean;
  installerAsset: UpdateInstallerAssetInfo | null;
}

export interface UpdateDownloadProgress {
  downloadedBytes: number;
  totalBytes: number | null;
  percent: number | null;
}

export interface DownloadedUpdateInfo {
  version: string;
  filePath: string;
  fileSizeBytes: number;
  sha256: string;
  checksumStatus: ChecksumStatus;
}

export interface UpdateStateSnapshot {
  currentVersion: string;
  channel: UpdateChannel;
  autoUpdateEnabled: boolean;
  skippedVersion: string | null;
  status: UpdateStatusKind;
  noReleasesForChannel: boolean;
  lastCheckedAt: string | null;
  availableRelease: UpdateReleaseInfo | null;
  downloadProgress: UpdateDownloadProgress | null;
  downloadedUpdate: DownloadedUpdateInfo | null;
  error: string | null;
}

export interface InstallUpdateResult {
  launched: boolean;
  installerPath: string;
}

const PREVIEW_APP_META: AppMeta = {
  appName: "Fictil",
  version: "0.3.0-beta.1",
  buildArch: "x86_64",
  osPlatform: "windows",
  license: "Apache-2.0",
  repoUrl: "https://github.com/plumbauris/Fictil",
  releasesUrl: "https://github.com/plumbauris/Fictil/releases",
  issuesUrl: "https://github.com/plumbauris/Fictil/issues",
  licenseUrl: "https://github.com/plumbauris/Fictil/blob/main/LICENSE",
};

function makePreviewUpdateState(
  overrides: Partial<UpdateStateSnapshot> = {},
): UpdateStateSnapshot {
  return {
    currentVersion: PREVIEW_APP_META.version,
    channel: "stable",
    autoUpdateEnabled: true,
    skippedVersion: null,
    status: "idle",
    noReleasesForChannel: false,
    lastCheckedAt: null,
    availableRelease: null,
    downloadProgress: null,
    downloadedUpdate: null,
    error: null,
    ...overrides,
  };
}

export async function getAppMeta(): Promise<AppMeta> {
  if (!isDesktopRuntime()) {
    return { ...PREVIEW_APP_META };
  }
  return invoke<AppMeta>("get_app_meta");
}

export async function getUpdateState(): Promise<UpdateStateSnapshot> {
  if (!isDesktopRuntime()) {
    return makePreviewUpdateState();
  }
  return invoke<UpdateStateSnapshot>("get_update_state");
}

export async function checkForUpdates(
  force = false,
): Promise<UpdateStateSnapshot> {
  if (!isDesktopRuntime()) {
    return makePreviewUpdateState({
      status: "up_to_date",
      lastCheckedAt: new Date().toISOString(),
    });
  }
  return invoke<UpdateStateSnapshot>("check_for_updates", { force });
}

export async function downloadUpdate(): Promise<UpdateStateSnapshot> {
  if (!isDesktopRuntime()) {
    throw new Error("Update downloads require the desktop runtime.");
  }
  return invoke<UpdateStateSnapshot>("download_update");
}

export async function cancelUpdateDownload(): Promise<UpdateStateSnapshot> {
  if (!isDesktopRuntime()) {
    return makePreviewUpdateState();
  }
  return invoke<UpdateStateSnapshot>("cancel_update_download");
}

export async function installDownloadedUpdate(
  allowStopRunningApps = false,
): Promise<InstallUpdateResult> {
  if (!isDesktopRuntime()) {
    throw new Error("Installing updates requires the desktop runtime.");
  }
  return invoke<InstallUpdateResult>("install_downloaded_update", {
    allowStopRunningApps,
  });
}

export async function skipUpdateVersion(
  version: string | null,
): Promise<UpdateStateSnapshot> {
  if (!isDesktopRuntime()) {
    return makePreviewUpdateState({ skippedVersion: version });
  }
  return invoke<UpdateStateSnapshot>("skip_update_version", { version });
}

export async function openExternalUrl(url: string): Promise<void> {
  if (!isDesktopRuntime()) {
    throw new Error("Opening external links requires the desktop runtime.");
  }
  return invoke<void>("open_external_url", { url });
}

export async function openFictilRootDir(): Promise<void> {
  if (!isDesktopRuntime()) {
    throw new Error("Opening the Fictil root directory requires the desktop runtime.");
  }
  return invoke<void>("open_fictil_root_dir");
}

export async function revealUpdateInstaller(filePath: string): Promise<void> {
  if (!isDesktopRuntime()) {
    throw new Error("Revealing the installer requires the desktop runtime.");
  }
  return invoke<void>("reveal_update_installer", { filePath });
}

// --- M6 Desktop Widgets RPC Bridges ---

export async function listWidgets(): Promise<WidgetSummary[]> {
  if (!isDesktopRuntime()) {
    return [];
  }
  const list = await invoke<WidgetSummary[]>("list_widgets");
  return Array.isArray(list) ? list : [];
}

export async function enableWidget(appId: string): Promise<WidgetSummary> {
  if (!isDesktopRuntime()) {
    throw new Error("Desktop widgets require the desktop runtime.");
  }
  return invoke<WidgetSummary>("enable_widget", { appId });
}

export async function disableWidget(appId: string): Promise<WidgetSummary> {
  if (!isDesktopRuntime()) {
    throw new Error("Desktop widgets require the desktop runtime.");
  }
  return invoke<WidgetSummary>("disable_widget", { appId });
}

export async function updateWidgetLayout(
  params: UpdateWidgetLayoutParams,
): Promise<WidgetSummary> {
  if (!isDesktopRuntime()) {
    throw new Error("Desktop widgets require the desktop runtime.");
  }
  return invoke<WidgetSummary>("update_widget_layout", {
    appId: params.appId,
    x: params.x ?? null,
    y: params.y ?? null,
    width: params.width ?? null,
    height: params.height ?? null,
    monitorId: params.monitorId ?? null,
    opacity: params.opacity ?? null,
  });
}

export async function setWidgetLayer(
  appId: string,
  layer: WidgetLayer,
): Promise<WidgetSummary> {
  if (!isDesktopRuntime()) {
    throw new Error("Desktop widgets require the desktop runtime.");
  }
  return invoke<WidgetSummary>("set_widget_layer", { appId, layer });
}

export async function setWidgetLocked(
  appId: string,
  locked: boolean,
): Promise<WidgetSummary> {
  if (!isDesktopRuntime()) {
    throw new Error("Desktop widgets require the desktop runtime.");
  }
  return invoke<WidgetSummary>("set_widget_locked", { appId, locked });
}

export async function openWidgetCompanion(
  appId: string,
): Promise<{ ok: boolean; app_id: string }> {
  if (!isDesktopRuntime()) {
    throw new Error("Desktop widgets require the desktop runtime.");
  }
  return invoke<{ ok: boolean; app_id: string }>("open_widget_companion", {
    appId,
  });
}

// --- M8-B AppContainer Isolation, Folder Grants, Network Audit & FictilGuard ---

export type IsolationLevel =
  | "appcontainer"
  | "userland_compat"
  | "host_user"
  | "host_admin";

export type NetworkPolicy = "offline" | "allowlist" | "full";

export type FolderAccessMode = "read_only" | "read_write";

export interface GrantedFolder {
  path: string;
  mode: FolderAccessMode;
}

export interface CapabilitySet {
  gpu: boolean;
  audio: boolean;
  camera: boolean;
  microphone: boolean;
  clipboard: boolean;
  interAppScopes?: string[];
}

export type AuditRiskLevel = "green" | "yellow" | "red";

export type DomainClassification =
  | "api"
  | "auth"
  | "cdn"
  | "telemetry"
  | "unknown";

export interface DetectedDomain {
  domain: string;
  classification: DomainClassification;
  sourceFile: string;
  recommendedAllow: boolean;
}

export interface AuditFinding {
  id: string;
  severity: AuditRiskLevel;
  category: string;
  titleZh: string;
  titleEn: string;
  detailZh: string;
  detailEn: string;
  file?: string | null;
  evidence?: string | null;
}

export interface DeclaredPermissions {
  isolationLevel: IsolationLevel;
  networkPolicy: NetworkPolicy;
  allowedDomains?: string[];
  capabilities?: CapabilitySet;
  fileAssociations?: string[];
  oauthSchemes?: string[];
}

export interface SecurityAuditReport {
  riskLevel: AuditRiskLevel;
  summaryZh: string;
  summaryEn: string;
  findings: AuditFinding[];
  detectedDomains: DetectedDomain[];
  recommendedPermissions: DeclaredPermissions;
  requiresAdminManifest: boolean;
  scannedFiles: number;
}

export interface AppPermissionsView {
  appId: string;
  isolationLevel: IsolationLevel;
  effectiveIsolation: IsolationLevel;
  degradedReason?: string | null;
  networkPolicy: NetworkPolicy;
  allowedDomains: string[];
  sessionAllowedDomains: string[];
  blockedDomains: string[];
  grantedFolders: GrantedFolder[];
  capabilities: CapabilitySet;
  appcontainerSid?: string | null;
  securityAudit?: SecurityAuditReport | null;
  guardRunning: boolean;
  updatedAt: string;
}

export type NetworkAuditDecision = "blocked" | "allowed";

export interface NetworkAuditEvent {
  id: number;
  appId: string;
  timestamp: string;
  host: string;
  port?: number | null;
  decision: NetworkAuditDecision;
  reason?: string | null;
}

export interface PendingNetworkAlert {
  id: string;
  appId: string;
  appName: string;
  host: string;
  port?: number | null;
  reason: string;
  timestamp: string;
  count: number;
}

export type NetworkAlertAction =
  | "allow_once"
  | "allow_always"
  | "block_always"
  | "dismiss";

export interface GuardStatus {
  installed: boolean;
  running: boolean;
  pipeReachable: boolean;
  serviceState: string;
  mode?: string | null;
  activeApps: number;
  activeFilters: number;
  binaryPath?: string | null;
}

export interface UpdateAppPermissionsInput {
  appId: string;
  isolationLevel?: IsolationLevel;
  networkPolicy?: NetworkPolicy;
  allowedDomains?: string[];
  blockedDomains?: string[];
  capabilities?: CapabilitySet;
}

const DOMAIN_PATTERN_RE = /^(?:\*\.)?[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$/i;

/**
 * Validates and normalizes a domain allowlist/blocklist entry on the client before RPC submission.
 * Accepts exact domains (`api.openai.com`) and wildcard subdomains (`*.github.com`), rejecting
 * schemes, ports, paths, and whitespace.
 */
export function normalizeDomainPatternInput(raw: string): string | null {
  const trimmed = raw.trim().replace(/\.+$/, "").toLowerCase();
  if (!trimmed || trimmed.length > 253) return null;
  if (trimmed.includes("/") || trimmed.includes("\\") || trimmed.includes(":")) {
    return null;
  }
  return DOMAIN_PATTERN_RE.test(trimmed) ? trimmed : null;
}

export async function getAppPermissions(appId: string): Promise<AppPermissionsView> {
  return invoke<AppPermissionsView>("get_app_permissions", { appId });
}

export async function updateAppPermissions(
  input: UpdateAppPermissionsInput,
): Promise<AppPermissionsView> {
  return invoke<AppPermissionsView>("update_app_permissions", {
    appId: input.appId,
    isolationLevel: input.isolationLevel ?? null,
    networkPolicy: input.networkPolicy ?? null,
    allowedDomains: input.allowedDomains ?? null,
    blockedDomains: input.blockedDomains ?? null,
    capabilities: input.capabilities ?? null,
  });
}

export async function grantAppFolder(
  appId: string,
  path: string,
  mode: FolderAccessMode,
): Promise<AppPermissionsView> {
  return invoke<AppPermissionsView>("grant_app_folder", { appId, path, mode });
}

export async function revokeAppFolder(
  appId: string,
  path: string,
): Promise<AppPermissionsView> {
  return invoke<AppPermissionsView>("revoke_app_folder", { appId, path });
}

export async function listNetworkAuditEvents(
  appId: string,
  limit = 50,
): Promise<NetworkAuditEvent[]> {
  if (!isDesktopRuntime()) return [];
  const res = await invoke<{ events: NetworkAuditEvent[] }>(
    "list_network_audit_events",
    { appId, limit },
  );
  return Array.isArray(res?.events) ? res.events : [];
}

export async function pollNetworkAlerts(
  appId?: string,
): Promise<PendingNetworkAlert[]> {
  if (!isDesktopRuntime()) return [];
  const res = await invoke<{ alerts: PendingNetworkAlert[] }>(
    "poll_network_alerts",
    { appId: appId ?? null },
  );
  return Array.isArray(res?.alerts) ? res.alerts : [];
}

export async function resolveNetworkAlert(params: {
  alertId?: string | null;
  appId: string;
  host: string;
  action: NetworkAlertAction;
}): Promise<{ ok: boolean; permissions: AppPermissionsView }> {
  return invoke<{ ok: boolean; permissions: AppPermissionsView }>(
    "resolve_network_alert",
    {
      alertId: params.alertId ?? null,
      appId: params.appId,
      host: params.host,
      action: params.action,
    },
  );
}

export async function runSecurityAudit(
  appId: string,
): Promise<SecurityAuditReport> {
  const res = await invoke<{ report: SecurityAuditReport }>(
    "run_security_audit",
    { appId },
  );
  return res.report;
}

export async function getGuardStatus(): Promise<GuardStatus> {
  if (!isDesktopRuntime()) {
    return {
      installed: false,
      running: false,
      pipeReachable: false,
      serviceState: "not_installed",
      mode: null,
      activeApps: 0,
      activeFilters: 0,
      binaryPath: null,
    };
  }
  return invoke<GuardStatus>("get_guard_status");
}

export async function installFictilGuard(): Promise<GuardStatus> {
  if (!isDesktopRuntime()) {
    throw new Error("Installing FictilGuard requires the desktop runtime.");
  }
  return invoke<GuardStatus>("install_fictil_guard");
}

export async function uninstallFictilGuard(): Promise<GuardStatus> {
  if (!isDesktopRuntime()) {
    throw new Error("Uninstalling FictilGuard requires the desktop runtime.");
  }
  return invoke<GuardStatus>("uninstall_fictil_guard");
}

// --- M8-C Internal Multi-Language Toolchain Pool & Portable .exe Bridges ---

export type ToolchainCategory =
  | "core"
  | "go"
  | "native_build"
  | "rust"
  | "dotnet";

export interface ToolchainStatus {
  id: string;
  displayName: string;
  category: ToolchainCategory;
  version: string;
  installed: boolean;
  installedVersion?: string | null;
  binaryPath: string;
  diskBytes: number;
  cacheBytes: number;
  requiresLicenseAcceptance: boolean;
  licenseUrl?: string | null;
  licenseSummaryZh?: string | null;
  licenseSummaryEn?: string | null;
}

export interface EnsureToolchainResult {
  ok: boolean;
  id: string;
  binaryPath: string;
  status: ToolchainStatus;
}

export interface UninstallToolchainResult {
  ok: boolean;
  id: string;
  reclaimedBytes: number;
  status: ToolchainStatus;
}

export type PeSubsystem = "gui" | "console" | "unknown";
export type PeSignatureStatus = "signed" | "unsigned" | "unknown";

export interface PeMetadata {
  fileName: string;
  fileSizeBytes: number;
  sha256: string;
  is64bit: boolean;
  subsystem: PeSubsystem;
  requiresAdmin: boolean;
  signatureStatus: PeSignatureStatus;
  hasAuthenticodeTable: boolean;
}

export const TOOLCHAIN_CATEGORY_ORDER: readonly ToolchainCategory[] = [
  "core",
  "go",
  "native_build",
  "rust",
  "dotnet",
] as const;

export function groupToolchainsByCategory(
  items: readonly ToolchainStatus[],
): { category: ToolchainCategory; items: ToolchainStatus[] }[] {
  const buckets = new Map<ToolchainCategory, ToolchainStatus[]>();
  for (const cat of TOOLCHAIN_CATEGORY_ORDER) {
    buckets.set(cat, []);
  }
  for (const item of items) {
    const list = buckets.get(item.category);
    if (list) {
      list.push(item);
    } else {
      buckets.set(item.category, [item]);
    }
  }
  const result: { category: ToolchainCategory; items: ToolchainStatus[] }[] = [];
  for (const cat of TOOLCHAIN_CATEGORY_ORDER) {
    const list = buckets.get(cat) ?? [];
    if (list.length > 0) {
      result.push({ category: cat, items: list });
    }
  }
  return result;
}

export function formatToolchainBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"] as const;
  let value = bytes;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  return idx === 0 ? `${Math.round(value)} B` : `${value.toFixed(value >= 100 ? 0 : 1)} ${units[idx]}`;
}

export async function listToolchains(): Promise<ToolchainStatus[]> {
  if (!isDesktopRuntime()) return [];
  const res = await invoke<{ toolchains: ToolchainStatus[] }>("list_toolchains");
  return Array.isArray(res?.toolchains) ? res.toolchains : [];
}

export async function ensureToolchain(
  id: string,
  licenseAccepted = false,
): Promise<EnsureToolchainResult> {
  return invoke<EnsureToolchainResult>("ensure_toolchain", {
    id,
    licenseAccepted,
  });
}

export async function uninstallToolchain(
  id: string,
  clearCache = false,
): Promise<UninstallToolchainResult> {
  return invoke<UninstallToolchainResult>("uninstall_toolchain", {
    id,
    clearCache,
  });
}

export async function inspectPortableExe(path: string): Promise<PeMetadata> {
  const res = await invoke<{ metadata: PeMetadata }>("inspect_portable_exe", {
    path,
  });
  return res.metadata;
}

export async function pickExeFile(
  initialDir?: string,
): Promise<string | null> {
  if (!isDesktopRuntime()) return null;
  return invoke<string | null>("pick_exe_file", {
    initialDir: initialDir ?? null,
  });
}

// --- M8-D Context Triggers, .fictil Recipe Packages, Upstream Sync & Prompt Creator ---

export interface ClipboardContextSnapshot {
  text: string | null;
  filePaths: string[];
  hasImage: boolean;
}

export type TriggerMatchKind =
  | "file_extension"
  | "regex"
  | "clipboard_image"
  | "clipboard_text";

export interface TriggerMatch {
  appId: string;
  appName: string;
  triggerId: string;
  triggerLabel: string;
  matchKind: TriggerMatchKind;
  matchedValue: string;
  priority: number;
}

export interface InvokeTriggerInput {
  appId: string;
  triggerId?: string | null;
  text?: string | null;
  filePath?: string | null;
  hasImage?: boolean;
  openWindow?: boolean;
  launch?: boolean;
}

export interface InvokeTriggerResult {
  ok: boolean;
  appId: string;
  grantedFile: string | null;
  triggerInboxPath: string;
  launch?: LaunchAppResult | null;
}

export interface FictilPackageMeta {
  formatVersion: number;
  exportedAt: string;
  appName: string;
  kind: AppKind;
  isWidget: boolean;
  sourceType: string;
  upstreamUrl?: string | null;
  upstreamRev?: string | null;
  hasUpstreamPatch: boolean;
  fileCount: number;
  manifestSha256: string;
}

export interface FictilPackageExportReport {
  outputPath: string;
  totalBytes: number;
  meta: FictilPackageMeta;
}

export interface FictilPackageInspectReport {
  meta: FictilPackageMeta;
  manifest: Record<string, unknown>;
  securityAudit: SecurityAuditReport;
}

export type UpstreamSyncStatus = "already_up_to_date" | "merged" | "conflicts";

export interface UpstreamSyncReport {
  status: UpstreamSyncStatus;
  safetyRev: string;
  mergedRev?: string | null;
  upstreamRev: string;
  incomingRev?: string | null;
  changedFiles: string[];
  conflictFiles: string[];
  rebuilt?: boolean;
  rebuildWarning?: string | null;
}

export type PromptSurfaceHint = "auto" | "web_window" | "desktop_widget";

export interface CreateFromPromptResult {
  ok: boolean;
  app_id: string;
  name: string;
  template_id: string;
  is_widget: boolean;
  kind: AppKind;
  prompt: string;
}

export function hasAnyTriggerContext(
  ctx: Pick<ClipboardContextSnapshot, "text" | "filePaths" | "hasImage">,
): boolean {
  return (
    Boolean(ctx.text && ctx.text.trim().length > 0) ||
    ctx.filePaths.length > 0 ||
    ctx.hasImage
  );
}

export function basenameFromPath(rawPath: string): string {
  const normalized = rawPath.replace(/[\\/]+$/, "");
  const parts = normalized.split(/[\\/]/);
  return parts[parts.length - 1] || rawPath;
}

export async function readClipboardContext(): Promise<ClipboardContextSnapshot> {
  if (!isDesktopRuntime()) {
    return { text: null, filePaths: [], hasImage: false };
  }
  return invoke<ClipboardContextSnapshot>("read_clipboard_context");
}

export async function pickFictilPackageFile(
  initialDir?: string,
): Promise<string | null> {
  if (!isDesktopRuntime()) return null;
  return invoke<string | null>("pick_fictil_package_file", {
    initialDir: initialDir ?? null,
  });
}

export async function saveFictilPackageFile(
  defaultName?: string,
  initialDir?: string,
): Promise<string | null> {
  if (!isDesktopRuntime()) return null;
  return invoke<string | null>("save_fictil_package_file", {
    defaultName: defaultName ?? null,
    initialDir: initialDir ?? null,
  });
}

export async function matchTriggers(params: {
  text?: string | null;
  filePaths?: string[] | null;
  hasImage?: boolean;
}): Promise<TriggerMatch[]> {
  if (!isDesktopRuntime()) return [];
  const res = await invoke<{ matches: TriggerMatch[] }>("match_triggers", {
    text: params.text ?? null,
    filePaths: params.filePaths ?? null,
    hasImage: params.hasImage ?? false,
  });
  return Array.isArray(res?.matches) ? res.matches : [];
}

export async function invokeTrigger(
  input: InvokeTriggerInput,
): Promise<InvokeTriggerResult> {
  return invoke<InvokeTriggerResult>("invoke_trigger", {
    appId: input.appId,
    triggerId: input.triggerId ?? null,
    text: input.text ?? null,
    filePath: input.filePath ?? null,
    hasImage: input.hasImage ?? false,
    openWindow: input.openWindow ?? true,
    launch: input.launch ?? true,
  });
}

export async function exportFictilPackage(
  appId: string,
  outPath: string,
): Promise<FictilPackageExportReport> {
  const res = await invoke<{ ok: boolean; report: FictilPackageExportReport }>(
    "export_fictil_package",
    { appId, outPath },
  );
  return res.report;
}

export async function inspectFictilPackage(
  path: string,
): Promise<FictilPackageInspectReport> {
  const res = await invoke<{ report: FictilPackageInspectReport }>(
    "inspect_fictil_package",
    { path },
  );
  return res.report;
}

export async function syncAppUpstream(
  appId: string,
): Promise<UpstreamSyncReport> {
  const res = await invoke<{
    ok: boolean;
    report: UpstreamSyncReport;
    rebuilt?: boolean;
    rebuild_warning?: string | null;
  }>("sync_app_upstream", { appId });
  return {
    ...res.report,
    rebuilt: Boolean(res.rebuilt),
    rebuildWarning: res.rebuild_warning ?? null,
  };
}

export async function createAppFromPrompt(params: {
  prompt: string;
  targetSurface?: PromptSurfaceHint;
  name?: string;
}): Promise<CreateFromPromptResult> {
  return invoke<CreateFromPromptResult>("create_app_from_prompt", {
    prompt: params.prompt,
    targetSurface: params.targetSurface ?? "auto",
    name: params.name ?? null,
  });
}
