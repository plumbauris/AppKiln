import {
  AI_PROVIDER_SECRET_KEYS,
  validateImportSource,
} from "./kilnApi";
import type {
  AppRecord,
  CuratedRecipeInfo,
  ImportValidationError,
  OnboardingJobSnapshot,
  PillPendingApproval,
  RecipeCategory,
  Settings,
} from "./kilnApi";
import { classifyOmniInput } from "./theme";

export type AppFilterTab = "all" | "running" | "ready" | "pending";

export type SettingsSection =
  | "general"
  | "ai"
  | "appearance"
  | "runtimes"
  | "advanced";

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
  kind: "onboarding_approval" | "companion_approval" | "onboarding_job";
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
        : "onboarding_approval";
    if (kind === "onboarding_approval") {
      onboardingApprovalAppIds.add(item.app_id);
    }
    const label =
      item.approval.summary_zh.trim() ||
      item.approval.summary_en.trim() ||
      item.approval.raw_command;
    items.push({
      id: `${kind}:${item.app_id}:${item.approval.id}`,
      kind,
      appId: item.app_id,
      appName: appNames.get(item.app_id) ?? item.app_id,
      jobId: item.source === "companion" ? null : item.job_id,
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

/**
 * Returns whether the secret store contains the API key required by the currently selected AI provider.
 */
export function hasConfiguredAiKey(
  settings: Settings | null,
  configuredKeys: readonly string[],
): boolean {
  if (!settings?.ai) {
    return false;
  }
  const requiredKey = AI_PROVIDER_SECRET_KEYS[settings.ai.provider];
  if (!requiredKey) {
    return false;
  }
  return configuredKeys.includes(requiredKey);
}
