import type { OnboardingJobTrackingState } from "./homeView";
import type {
  AppRecord,
  ApprovalRequest,
  OnboardingPhase,
  StudioStartedJobRef,
} from "./fictilApi";

export interface StudioQuickPrompt {
  id: string;
  label: string;
  prompt: string;
  focusedAppId?: string;
  attachDiagnostics?: boolean;
}

export interface ShortcutEventLike {
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
  key: string;
  code?: string;
  isComposing?: boolean;
  target?: {
    tagName?: string;
    isContentEditable?: boolean;
    closest?: (sel: string) => unknown;
  } | null;
}

const EDITABLE_TAG_NAMES = new Set(["INPUT", "TEXTAREA", "SELECT"]);
const MAX_QUICK_PROMPTS = 4;
const MAX_TROUBLESHOOT_PROMPTS = 2;

function isAppTroubled(
  app: AppRecord,
  hasActiveJob: boolean,
  phase: OnboardingPhase["phase"] | undefined,
): boolean {
  if (app.state === "uninstalling" || hasActiveJob) {
    return false;
  }
  if (
    phase === "failed" ||
    phase === "cancelled" ||
    phase === "unsupported"
  ) {
    return true;
  }
  return app.state === "importing";
}

function getGeneralQuickPrompts(locale: "zh-CN" | "en"): StudioQuickPrompt[] {
  if (locale === "en") {
    return [
      {
        id: "general:runtimes-mirrors",
        label: "Check runtimes & mirrors",
        prompt:
          "Check portable runtimes (uv, Node, pnpm, MinGit) and current mirror settings, and let me know if anything should be installed or adjusted.",
      },
      {
        id: "general:import-repo-recipe",
        label: "Import repo or recipe",
        prompt:
          "Show available curated recipes or guide me on importing a GitHub repository or local folder into an isolated sandbox.",
      },
      {
        id: "general:storage-disk-saver",
        label: "Inspect disk usage",
        prompt:
          "Inspect Fictil storage usage across sandboxes, caches, and temp folders, and summarize what Disk Saver can reclaim.",
      },
      {
        id: "general:apps-health",
        label: "Review app library",
        prompt:
          "Summarize the status of my imported apps, which ones are running or ready to install, and any issues worth checking.",
      },
    ];
  }

  return [
    {
      id: "general:runtimes-mirrors",
      label: "检查运行时与镜像源",
      prompt:
        "检查内置便携运行时（uv、Node、pnpm、MinGit）和当前镜像源配置，看看是否有需要安装或优化的项目。",
    },
    {
      id: "general:import-repo-recipe",
      label: "导入仓库或精选模板",
      prompt:
        "查看可用的精选配方，或协助我把 GitHub 仓库 / 本地项目导入到隔离沙盒。",
    },
    {
      id: "general:storage-disk-saver",
      label: "查看磁盘占用与瘦身",
      prompt:
        "统计各应用沙盒、依赖缓存和临时目录的磁盘占用，并说明运行磁盘瘦身能回收多少空间。",
    },
    {
      id: "general:apps-health",
      label: "巡检应用库状态",
      prompt:
        "汇总当前应用库状态：哪些正在运行、哪些可安装快捷方式，以及是否有需要处理的异常。",
    },
  ];
}

/**
 * Generates a tailored bilingual troubleshooting prompt for a specific app and onboarding phase.
 */
export function buildTroubleshootPrompt(
  app: Pick<AppRecord, "id" | "name" | "state">,
  phase: OnboardingPhase["phase"] | undefined,
  locale: "zh-CN" | "en",
): string {
  const effectivePhase =
    phase ?? (app.state === "importing" ? "importing" : undefined);

  if (locale === "en") {
    switch (effectivePhase) {
      case "failed":
        return `Diagnose why onboarding failed for "${app.name}" (${app.id}). Inspect its manifest, recent logs, and sandbox files, then suggest or apply a safe fix.`;
      case "cancelled":
        return `Review where "${app.name}" (${app.id}) stopped when onboarding was cancelled, check its current sandbox state, and help me retry or repair it.`;
      case "unsupported":
        return `Explain why "${app.name}" (${app.id}) was marked unsupported, inspect its project files and dependencies, and check whether it can be adapted to run.`;
      case "importing":
      case "scanning":
      case "awaiting_install_plan":
      case "awaiting_secrets":
      case "provisioning_runtimes":
      case "configuring_with_ai":
      case "installing_deps":
      case "launching":
      case "self_healing":
        return `"${app.name}" (${app.id}) has an incomplete onboarding state (${effectivePhase}) with no active job. Inspect its sandbox and logs and help resume or fix setup.`;
      default:
        return `Inspect "${app.name}" (${app.id}) status, manifest, and recent logs to diagnose any runtime or configuration issues.`;
    }
  }

  switch (effectivePhase) {
    case "failed":
      return `诊断「${app.name}」（${app.id}）装配失败的原因：请查看它的清单、最近日志和沙盒文件，并给出或执行修复方案。`;
    case "cancelled":
      return `检查「${app.name}」（${app.id}）在取消装配时的当前状态与残留文件，帮我决定如何重试或清理修复。`;
    case "unsupported":
      return `分析「${app.name}」（${app.id}）被判定为暂不支持的原因，检查项目结构与依赖，看看是否能调整配置后运行。`;
    case "importing":
    case "scanning":
    case "awaiting_install_plan":
    case "awaiting_secrets":
    case "provisioning_runtimes":
    case "configuring_with_ai":
    case "installing_deps":
    case "launching":
    case "self_healing":
      return `「${app.name}」（${app.id}）处于未完成的导入状态（${effectivePhase}）且后台无运行任务，请检查沙盒与日志并协助恢复或修复。`;
    default:
      return `检查「${app.name}」（${app.id}）的当前状态、清单配置与最近日志，排查潜在的运行或依赖问题。`;
  }
}

/**
 * Builds up to 4 quick-action prompts for the Studio Home AI assistant,
 * prioritizing up to 2 failed, cancelled, unsupported, or incomplete apps.
 */
export function buildStudioQuickPrompts(
  apps: readonly AppRecord[],
  activeJobs: Readonly<Record<string, string>>,
  lastPhases: Readonly<Record<string, OnboardingPhase["phase"]>>,
  locale: "zh-CN" | "en",
): StudioQuickPrompt[] {
  const prompts: StudioQuickPrompt[] = [];

  for (const app of apps) {
    if (prompts.length >= MAX_TROUBLESHOOT_PROMPTS) {
      break;
    }
    const jobId = activeJobs[app.id];
    const hasActiveJob = typeof jobId === "string" && jobId.trim().length > 0;
    const phase = lastPhases[app.id];
    if (!isAppTroubled(app, hasActiveJob, phase)) {
      continue;
    }
    prompts.push({
      id: `troubleshoot:${app.id}`,
      label:
        locale === "en" ? `Diagnose ${app.name}` : `诊断「${app.name}」`,
      prompt: buildTroubleshootPrompt(app, phase, locale),
      focusedAppId: app.id,
      attachDiagnostics: true,
    });
  }

  for (const general of getGeneralQuickPrompts(locale)) {
    if (prompts.length >= MAX_QUICK_PROMPTS) {
      break;
    }
    prompts.push(general);
  }

  return prompts;
}

/**
 * Returns true only for bare `Ctrl+J` outside IME composition, editable fields,
 * and active hotkey-recording controls.
 */
export function shouldToggleStudioAssistantShortcut(
  event: ShortcutEventLike,
  hasActiveHotkeyRecorder = false,
): boolean {
  if (
    !event.ctrlKey ||
    event.altKey ||
    event.shiftKey ||
    event.metaKey ||
    event.isComposing ||
    hasActiveHotkeyRecorder
  ) {
    return false;
  }

  const isKeyJ =
    event.code === "KeyJ" || event.key.toLowerCase() === "j";
  if (!isKeyJ) {
    return false;
  }

  const target = event.target;
  if (target) {
    const tag = target.tagName?.toUpperCase();
    if (tag && EDITABLE_TAG_NAMES.has(tag)) {
      return false;
    }
    if (target.isContentEditable) {
      return false;
    }
    if (typeof target.closest === "function") {
      if (target.closest('[data-fictil-hotkey-recording="true"]')) {
        return false;
      }
      if (
        target.closest('[contenteditable="true"], [contenteditable=""]')
      ) {
        return false;
      }
    }
  }

  return true;
}

/**
 * Returns true only for bare `Enter` (no Shift, modifiers, or IME composition).
 */
export function shouldSubmitAssistantComposer(event: {
  key: string;
  shiftKey: boolean;
  isComposing?: boolean;
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
}): boolean {
  return (
    event.key === "Enter" &&
    !event.shiftKey &&
    !event.isComposing &&
    !event.altKey &&
    !event.ctrlKey &&
    !event.metaKey
  );
}

/**
 * High-risk approvals disallow "trust_session" and require explicit per-action confirmation.
 */
export function isHighRiskApproval(
  request: Pick<ApprovalRequest, "allow_trust_session">,
): boolean {
  return request.allow_trust_session === false;
}

/**
 * Returns true for onboarding phases that offer one-click AI troubleshooting.
 */
export function canTroubleshootFromPhase(
  phase: OnboardingPhase["phase"] | undefined,
): boolean {
  return phase === "failed" || phase === "cancelled" || phase === "unsupported";
}

/**
 * Merges a job started by the Studio Home AI assistant into `OnboardingJobTrackingState`,
 * clearing any stale terminal `lastJobsByApp` entry for that app without disturbing other apps.
 */
export function reconcileStartedJobFromAssistant(
  prev: OnboardingJobTrackingState,
  startedJob: StudioStartedJobRef | null | undefined,
): OnboardingJobTrackingState {
  if (!startedJob) {
    return prev;
  }
  const appId = startedJob.app_id.trim();
  const jobId = startedJob.job_id.trim();
  if (!appId || !jobId) {
    return prev;
  }
  if (
    prev.activeJobsByApp[appId] === jobId &&
    !(appId in prev.lastJobsByApp)
  ) {
    return prev;
  }

  let nextLast = prev.lastJobsByApp;
  if (appId in prev.lastJobsByApp) {
    nextLast = { ...prev.lastJobsByApp };
    delete nextLast[appId];
  }

  return {
    activeJobsByApp: { ...prev.activeJobsByApp, [appId]: jobId },
    lastJobsByApp: nextLast,
  };
}
