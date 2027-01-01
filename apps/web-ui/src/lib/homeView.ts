import {
  isLocalCliProtocol,
  isTerminalOnboardingPhase,
  validateImportSource,
} from "./fictilApi";
import {
  isOpenAiLoopbackUrl,
  resolveActiveAiSelection,
} from "./aiCatalog";
import type {
  AppRecord,
  CuratedRecipeInfo,
  ImportValidationError,
  OnboardingJobSnapshot,
  OnboardingPhase,
  PillAppEntry,
  PillPendingApproval,
  RecipeCategory,
  Settings,
} from "./fictilApi";
import { classifyOmniInput } from "./theme";

export type AppFilterTab = "all" | "running" | "ready" | "pending";

export type SettingsSection =
  | "general"
  | "ai"
  | "appearance"
  | "runtimes"
  | "advanced"
  | "about";

export type HomeOmniAction =
  | { kind: "empty" }
  | { kind: "search"; query: string }
  | { kind: "git"; url: string; error: ImportValidationError }
  | { kind: "local_dir"; path: string; error: ImportValidationError }
  | { kind: "zip"; path: string; error: ImportValidationError };

export type RecipeLibraryMatch =
  | { status: "available" }
  | { status: "in_library"; app: AppRecord }
  | { status: "assembling"; app: AppRecord; jobId: string }
  | { status: "incomplete"; app: AppRecord };

export interface PendingBannerItem {
  id: string;
  kind:
    | "onboarding_approval"
    | "companion_approval"
    | "studio_assistant_approval"
    | "onboarding_job";
  appId: string;
  appName: string;
  jobId: string | null;
  label: string;
}

export interface AppFilterCounts {
  all: number;
  running: number;
  ready: number;
  pending: number;
}

function matchesAppFilterTab(
  app: AppRecord,
  runningSet: ReadonlySet<string>,
  filter: AppFilterTab,
): boolean {
  switch (filter) {
    case "all":
      return true;
    case "running":
      return runningSet.has(app.id);
    case "ready":
      return app.state === "draft" || app.state === "installed";
    case "pending":
      return app.state === "importing" || app.state === "uninstalling";
  }
}

/**
 * Classifies Studio Home Omni bar input into search, Git URL, local folder, or `.zip` archive action.
 */
export function classifyHomeOmniAction(raw: string): HomeOmniAction {
  const classified = classifyOmniInput(raw);
  switch (classified.kind) {
    case "empty":
      return { kind: "empty" };
    case "search":
      return { kind: "search", query: classified.value };
    case "git_url":
      return {
        kind: "git",
        url: classified.value,
        error: classified.error,
      };
    case "local_path":
      if (classified.value.toLowerCase().endsWith(".zip")) {
        return {
          kind: "zip",
          path: classified.value,
          error: validateImportSource("zip", classified.value),
        };
      }
      return {
        kind: "local_dir",
        path: classified.value,
        error: classified.error,
      };
  }
}

/**
 * Computes per-tab counts for the Studio Home app library filter strip.
 */
export function computeAppFilterCounts(
  apps: readonly AppRecord[],
  runningSet: ReadonlySet<string>,
): AppFilterCounts {
  let running = 0;
  let ready = 0;
  let pending = 0;

  for (const app of apps) {
    if (matchesAppFilterTab(app, runningSet, "running")) {
      running += 1;
    }
    if (matchesAppFilterTab(app, runningSet, "ready")) {
      ready += 1;
    }
    if (matchesAppFilterTab(app, runningSet, "pending")) {
      pending += 1;
    }
  }

  return {
    all: apps.length,
    running,
    ready,
    pending,
  };
}

/**
 * Filters library apps by status tab first, then by case-insensitive substring on `name` or `id`.
 */
export function filterAppsByTabAndQuery(
  apps: readonly AppRecord[],
  runningSet: ReadonlySet<string>,
  filter: AppFilterTab,
  query: string,
): AppRecord[] {
  const needle = query.trim().toLowerCase();
  return apps.filter((app) => {
    if (!matchesAppFilterTab(app, runningSet, filter)) {
      return false;
    }
    if (!needle) {
      return true;
    }
    return (
      app.name.toLowerCase().includes(needle) ||
      app.id.toLowerCase().includes(needle)
    );
  });
}

/**
 * Filters curated recipes by category and optional case-insensitive search query across names, descriptions, and stack.
 */
export function filterRecipesByCategoryAndQuery(
  recipes: readonly CuratedRecipeInfo[],
  category: RecipeCategory | "all",
  query: string,
): CuratedRecipeInfo[] {
  const needle = query.trim().toLowerCase();
  return recipes.filter((recipe) => {
    if (category !== "all" && recipe.category !== category) {
      return false;
    }
    if (!needle) {
      return true;
    }
    return (
      recipe.name_zh.toLowerCase().includes(needle) ||
      recipe.name_en.toLowerCase().includes(needle) ||
      recipe.description_zh.toLowerCase().includes(needle) ||
      recipe.description_en.toLowerCase().includes(needle) ||
      recipe.stack.some((item) => item.toLowerCase().includes(needle))
    );
  });
}

/**
 * Matches a curated recipe against existing library apps, ranking installed > draft > importing(active) > importing(incomplete).
 */
export function matchRecipeToLibrary(
  recipe: CuratedRecipeInfo,
  apps: readonly AppRecord[],
  activeJobsByApp: Readonly<Record<string, string>>,
): RecipeLibraryMatch {
  const targetEn = recipe.name_en.trim().toLowerCase();
  const targetZh = recipe.name_zh.trim().toLowerCase();

  let bestRank = Number.POSITIVE_INFINITY;
  let bestMatch: RecipeLibraryMatch = { status: "available" };

  for (const app of apps) {
    if (app.state === "uninstalling") {
      continue;
    }
    const normalizedName = app.name.trim().toLowerCase();
    if (
      !normalizedName ||
      (normalizedName !== targetEn && normalizedName !== targetZh)
    ) {
      continue;
    }

    let rank: number;
    let candidate: RecipeLibraryMatch;

    if (app.state === "installed") {
      rank = 0;
      candidate = { status: "in_library", app };
    } else if (app.state === "draft") {
      rank = 1;
      candidate = { status: "in_library", app };
    } else {
      const activeJobId = activeJobsByApp[app.id];
      if (typeof activeJobId === "string" && activeJobId.trim().length > 0) {
        rank = 2;
        candidate = { status: "assembling", app, jobId: activeJobId };
      } else {
        rank = 3;
        candidate = { status: "incomplete", app };
      }
    }

    if (rank < bestRank) {
      bestRank = rank;
      bestMatch = candidate;
    }
  }

  return bestMatch;
}

/**
 * Builds prioritized pending banner items (approvals first, then active onboarding jobs without an onboarding approval).
 */
export function buildPendingBannerItems(
  approvals: readonly PillPendingApproval[],
  activeJobs: readonly OnboardingJobSnapshot[],
  apps: readonly AppRecord[],
  locale: "zh-CN" | "en" = "zh-CN",
): PendingBannerItem[] {
  const appNames = new Map<string, string>();
  for (const app of apps) {
    appNames.set(app.id, app.name);
  }

  const items: PendingBannerItem[] = [];
  const onboardingApprovalAppIds = new Set<string>();

  for (const item of approvals) {
    const kind =
      item.source === "companion"
        ? "companion_approval"
        : item.source === "studio_assistant"
          ? "studio_assistant_approval"
          : "onboarding_approval";
    if (kind === "onboarding_approval") {
      onboardingApprovalAppIds.add(item.app_id);
    }
    const label =
      locale === "en"
        ? item.approval.summary_en.trim() ||
          item.approval.summary_zh.trim() ||
          item.approval.raw_command
        : item.approval.summary_zh.trim() ||
          item.approval.summary_en.trim() ||
          item.approval.raw_command;
    const appName =
      appNames.get(item.app_id) ??
      (kind === "studio_assistant_approval" && item.app_id === "studio"
        ? locale === "en"
          ? "Global"
          : "全局"
        : item.app_id);
    items.push({
      id: `${kind}:${item.app_id}:${item.approval.id}`,
      kind,
      appId: item.app_id,
      appName,
      jobId: item.source === "onboarding" ? item.job_id : null,
      label,
    });
  }

  for (const job of activeJobs) {
    if (onboardingApprovalAppIds.has(job.app_id)) {
      continue;
    }
    items.push({
      id: `onboarding_job:${job.job_id}`,
      kind: "onboarding_job",
      appId: job.app_id,
      appName: appNames.get(job.app_id) ?? job.app_id,
      jobId: job.job_id,
      label: job.phase.phase,
    });
  }

  return items;
}

export interface LastOnboardingJobInfo {
  jobId: string;
  phase?: OnboardingPhase["phase"];
}

export interface OnboardingJobTrackingState {
  activeJobsByApp: Record<string, string>;
  lastJobsByApp: Record<string, LastOnboardingJobInfo>;
}

/**
 * Reconciles active onboarding jobs per app against either an authoritative
 * `getPillSummary().active_jobs` list (`summaryJobs !== null`) or a
 * non-authoritative `importingIds` fallback (`summaryJobs === null`).
 */
export function reconcileActiveJobs(
  prev: Readonly<Record<string, string>>,
  summaryJobs: readonly OnboardingJobSnapshot[] | null,
  importingIds?: ReadonlySet<string>,
): Record<string, string> {
  const next: Record<string, string> = {};

  if (summaryJobs !== null) {
    for (const job of summaryJobs) {
      if (isTerminalOnboardingPhase(job.phase.phase)) {
        continue;
      }
      next[job.app_id] = job.job_id;
    }
  } else {
    for (const [appId, jobId] of Object.entries(prev)) {
      if (!importingIds || importingIds.has(appId)) {
        next[appId] = jobId;
      }
    }
  }

  const nextKeys = Object.keys(next);
  const prevKeys = Object.keys(prev);
  if (
    nextKeys.length === prevKeys.length &&
    nextKeys.every((key) => prev[key] === next[key])
  ) {
    return prev as Record<string, string>;
  }

  return next;
}

/**
 * Reconciles both `activeJobsByApp` and `lastJobsByApp` against an
 * authoritative `getPillSummary()` snapshot, preserving dropped `jobId`s for
 * apps that remain in `"importing"` state so cards switch to incomplete/retry
 * while still allowing log inspection.
 */
export function reconcileJobTrackingWithSummary(
  prev: OnboardingJobTrackingState,
  summaryJobs: readonly OnboardingJobSnapshot[],
  summaryApps?: readonly Pick<PillAppEntry, "id" | "state">[],
): OnboardingJobTrackingState {
  const nextActive = reconcileActiveJobs(prev.activeJobsByApp, summaryJobs);
  const appStateById = summaryApps
    ? new Map(summaryApps.map((app) => [app.id, app.state]))
    : null;

  let lastChanged = false;
  const nextLast: Record<string, LastOnboardingJobInfo> = {};

  for (const [appId, info] of Object.entries(prev.lastJobsByApp)) {
    const appState = appStateById?.get(appId);
    if (!appStateById || appState === "importing") {
      nextLast[appId] = info;
    } else {
      lastChanged = true;
    }
  }

  for (const [appId, prevJobId] of Object.entries(prev.activeJobsByApp)) {
    if (appId in nextActive) {
      continue;
    }
    const appState = appStateById?.get(appId);
    if (!appStateById || appState === "importing") {
      if (nextLast[appId]?.jobId !== prevJobId) {
        nextLast[appId] = { jobId: prevJobId };
        lastChanged = true;
      }
    }
  }

  if (nextActive === prev.activeJobsByApp && !lastChanged) {
    return prev;
  }

  return {
    activeJobsByApp: nextActive,
    lastJobsByApp: lastChanged ? nextLast : prev.lastJobsByApp,
  };
}

/**
 * Returns whether the active AI provider has a selected model and either an OpenAI-compatible local
 * loopback endpoint or the required API key present in the secret store.
 */
export function hasConfiguredAiKey(
  settings: Settings | null | undefined,
  configuredKeys: readonly string[],
): boolean {
  if (!settings?.ai) {
    return false;
  }
  const { provider, model } = resolveActiveAiSelection(settings.ai);
  if (!provider || !model || !model.id.trim()) {
    return false;
  }
  if (
    isLocalCliProtocol(provider.protocol) ||
    isOpenAiLoopbackUrl(provider.protocol, provider.baseUrl)
  ) {
    return true;
  }
  return configuredKeys.includes(provider.secretKeyName);
}
