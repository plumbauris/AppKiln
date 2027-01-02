import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import {
  buildStudioQuickPrompts,
  buildTroubleshootPrompt,
  canTroubleshootFromPhase,
  isHighRiskApproval,
  reconcileStartedJobFromAssistant,
  shouldSubmitAssistantComposer,
  shouldToggleStudioAssistantShortcut,
} from "../lib/studioAssistant";
import type { ShortcutEventLike } from "../lib/studioAssistant";
import {
  normalizeAiConfigForUi,
  resolveActiveAiSelection,
} from "../lib/aiCatalog";
import { buildPendingBannerItems, hasConfiguredAiKey } from "../lib/homeView";
import type { OnboardingJobTrackingState } from "../lib/homeView";
import type {
  AiConfig,
  AppRecord,
  ApprovalRequest,
  OnboardingJobSnapshot,
  OnboardingPhase,
  PillPendingApproval,
  Settings,
} from "../lib/fictilApi";

function makeApp(
  overrides: Partial<AppRecord> & { id: string; name: string },
): AppRecord {
  return {
    state: "installed",
    kind: "web",
    sandboxPath: `D:\\Fictil\\sandboxes\\${overrides.id}`,
    shortcutPaths: [],
    installedTag: null,
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-01T00:00:00Z",
    ...overrides,
  };
}

function makeApproval(overrides: Partial<ApprovalRequest> = {}): ApprovalRequest {
  return {
    id: "apr-1",
    app_id: "app-1",
    action_kind: "run_command",
    title_zh: "执行命令",
    title_en: "Run command",
    summary_zh: "运行安装脚本",
    summary_en: "Run setup script",
    impact_zh: "将在沙箱目录执行",
    impact_en: "Executes inside sandbox",
    raw_command: "pnpm install",
    ...overrides,
  };
}

function makeShortcutEvent(
  overrides: Partial<ShortcutEventLike> = {},
): ShortcutEventLike {
  return {
    ctrlKey: true,
    altKey: false,
    shiftKey: false,
    metaKey: false,
    key: "j",
    code: "KeyJ",
    isComposing: false,
    target: { tagName: "DIV", isContentEditable: false },
    ...overrides,
  };
}

describe("buildStudioQuickPrompts", () => {
  it("prioritizes up to 2 failed/incomplete/unsupported apps and fills to 4 total", () => {
    const apps: AppRecord[] = [
      makeApp({ id: "app-ok", name: "Healthy App", state: "installed" }),
      makeApp({ id: "app-running", name: "Running Import", state: "importing" }),
      makeApp({ id: "app-fail-1", name: "Broken Notes", state: "importing" }),
      makeApp({ id: "app-fail-2", name: "Half Setup", state: "importing" }),
      makeApp({ id: "app-fail-3", name: "Unsupported Tool", state: "draft" }),
    ];
    const activeJobs = { "app-running": "job-run-1" };
    const lastPhases = {
      "app-fail-1": "failed" as const,
      "app-fail-2": "cancelled" as const,
      "app-fail-3": "unsupported" as const,
    };

    const zhPrompts = buildStudioQuickPrompts(apps, activeJobs, lastPhases, "zh-CN");
    expect(zhPrompts).toHaveLength(4);
    expect(zhPrompts[0].focusedAppId).toBe("app-fail-1");
    expect(zhPrompts[0].attachDiagnostics).toBe(true);
    expect(zhPrompts[0].label).toContain("Broken Notes");
    expect(zhPrompts[0].prompt).toContain("Broken Notes");

    expect(zhPrompts[1].focusedAppId).toBe("app-fail-2");
    expect(zhPrompts[1].attachDiagnostics).toBe(true);
    expect(zhPrompts[1].label).toContain("Half Setup");
    expect(zhPrompts[1].prompt).toContain("Half Setup");

    // 3rd troubled app is capped at 2 prioritized app prompts; remaining 2 are general ops prompts
    expect(zhPrompts[2].focusedAppId).toBeUndefined();
    expect(zhPrompts[3].focusedAppId).toBeUndefined();
    expect(new Set(zhPrompts.map((p) => p.id)).size).toBe(4);
  });

  it("skips actively running importing apps and fills 4 general prompts when all apps are healthy", () => {
    const apps: AppRecord[] = [
      makeApp({ id: "app-1", name: "Calculator", state: "installed" }),
      makeApp({ id: "app-2", name: "Busy App", state: "importing" }),
    ];
    const prompts = buildStudioQuickPrompts(
      apps,
      { "app-2": "job-active" },
      {},
      "en",
    );
    expect(prompts).toHaveLength(4);
    expect(prompts.every((p) => p.focusedAppId === undefined)).toBe(true);
    expect(prompts.every((p) => p.label.trim().length > 0 && p.prompt.trim().length > 0)).toBe(
      true,
    );
  });
});

describe("buildTroubleshootPrompt", () => {
  it("generates tailored bilingual prompts for failed, cancelled, unsupported, importing, and general states", () => {
    const app = { id: "demo-1", name: "Demo Canvas", state: "importing" as const };

    const failedZh = buildTroubleshootPrompt(app, "failed", "zh-CN");
    const cancelledEn = buildTroubleshootPrompt(app, "cancelled", "en");
    const unsupportedZh = buildTroubleshootPrompt(app, "unsupported", "zh-CN");
    const importingEn = buildTroubleshootPrompt(app, "importing", "en");
    const generalEn = buildTroubleshootPrompt(
      { id: "demo-1", name: "Demo Canvas", state: "installed" },
      undefined,
      "en",
    );

    expect(failedZh).toContain("Demo Canvas");
    expect(cancelledEn).toContain("Demo Canvas");
    expect(unsupportedZh).toContain("Demo Canvas");
    expect(importingEn).toContain("Demo Canvas");
    expect(generalEn).toContain("Demo Canvas");

    expect(failedZh).not.toBe(unsupportedZh);
    expect(cancelledEn).not.toBe(importingEn);
    expect(importingEn).not.toBe(generalEn);
  });
});

describe("shouldToggleStudioAssistantShortcut", () => {
  it("returns true only for bare Ctrl+J on non-editable targets", () => {
    expect(shouldToggleStudioAssistantShortcut(makeShortcutEvent())).toBe(true);
    expect(
      shouldToggleStudioAssistantShortcut(
        makeShortcutEvent({ key: "J", code: undefined }),
      ),
    ).toBe(true);
  });

  it("returns false for wrong keys, extra modifiers, or IME composition", () => {
    expect(
      shouldToggleStudioAssistantShortcut(makeShortcutEvent({ key: "k", code: "KeyK" })),
    ).toBe(false);
    expect(
      shouldToggleStudioAssistantShortcut(makeShortcutEvent({ ctrlKey: false })),
    ).toBe(false);
    expect(
      shouldToggleStudioAssistantShortcut(makeShortcutEvent({ altKey: true })),
    ).toBe(false);
    expect(
      shouldToggleStudioAssistantShortcut(makeShortcutEvent({ shiftKey: true })),
    ).toBe(false);
    expect(
      shouldToggleStudioAssistantShortcut(makeShortcutEvent({ metaKey: true })),
    ).toBe(false);
    expect(
      shouldToggleStudioAssistantShortcut(makeShortcutEvent({ isComposing: true })),
    ).toBe(false);
  });

  it("returns false inside editable elements or hotkey recording controls", () => {
    for (const tagName of ["INPUT", "TEXTAREA", "SELECT", "input"]) {
      expect(
        shouldToggleStudioAssistantShortcut(
          makeShortcutEvent({ target: { tagName, isContentEditable: false } }),
        ),
        tagName,
      ).toBe(false);
    }

    expect(
      shouldToggleStudioAssistantShortcut(
        makeShortcutEvent({ target: { tagName: "DIV", isContentEditable: true } }),
      ),
    ).toBe(false);

    expect(
      shouldToggleStudioAssistantShortcut(
        makeShortcutEvent({
          target: {
            tagName: "DIV",
            isContentEditable: false,
            closest: (sel: string) =>
              sel.includes("data-fictil-hotkey-recording") ? {} : null,
          },
        }),
      ),
    ).toBe(false);

    expect(shouldToggleStudioAssistantShortcut(makeShortcutEvent(), true)).toBe(
      false,
    );
  });
});

describe("shouldSubmitAssistantComposer", () => {
  it("submits only on bare Enter without Shift, modifiers, or IME composition", () => {
    expect(
      shouldSubmitAssistantComposer({ key: "Enter", shiftKey: false, isComposing: false }),
    ).toBe(true);
    expect(
      shouldSubmitAssistantComposer({ key: "Enter", shiftKey: false }),
    ).toBe(true);

    expect(
      shouldSubmitAssistantComposer({ key: "Enter", shiftKey: true, isComposing: false }),
    ).toBe(false);
    expect(
      shouldSubmitAssistantComposer({ key: "Enter", shiftKey: false, isComposing: true }),
    ).toBe(false);
    expect(
      shouldSubmitAssistantComposer({ key: "Enter", shiftKey: false, ctrlKey: true }),
    ).toBe(false);
    expect(
      shouldSubmitAssistantComposer({ key: "Enter", shiftKey: false, altKey: true }),
    ).toBe(false);
    expect(
      shouldSubmitAssistantComposer({ key: "Enter", shiftKey: false, metaKey: true }),
    ).toBe(false);
    expect(
      shouldSubmitAssistantComposer({ key: "a", shiftKey: false, isComposing: false }),
    ).toBe(false);
  });
});

describe("isHighRiskApproval", () => {
  it("returns true only when allow_trust_session is strictly false", () => {
    expect(isHighRiskApproval(makeApproval({ allow_trust_session: false }))).toBe(
      true,
    );
    expect(isHighRiskApproval(makeApproval({ allow_trust_session: true }))).toBe(
      false,
    );
    expect(isHighRiskApproval(makeApproval({ allow_trust_session: undefined }))).toBe(
      false,
    );
  });
});

describe("approval.singleConfirmNotice i18n parity", () => {
  it("defines non-empty approval.singleConfirmNotice and aligned actionKinds in both zh-CN and en", () => {
    const zhApproval = (
      zhCN as {
        approval?: {
          singleConfirmNotice?: string;
          actionKinds?: Record<string, string>;
        };
      }
    ).approval;
    const enApproval = (
      en as {
        approval?: {
          singleConfirmNotice?: string;
          actionKinds?: Record<string, string>;
        };
      }
    ).approval;
    const zhNotice = zhApproval?.singleConfirmNotice;
    const enNotice = enApproval?.singleConfirmNotice;
    expect(typeof zhNotice).toBe("string");
    expect(typeof enNotice).toBe("string");
    expect(zhNotice!.trim().length).toBeGreaterThan(0);
    expect(enNotice!.trim().length).toBeGreaterThan(0);

    const zhKinds = Object.keys(zhApproval?.actionKinds ?? {}).sort();
    const enKinds = Object.keys(enApproval?.actionKinds ?? {}).sort();
    expect(zhKinds.length).toBeGreaterThanOrEqual(16);
    expect(zhKinds).toEqual(enKinds);
    for (const key of zhKinds) {
      expect(zhApproval!.actionKinds![key].trim().length).toBeGreaterThan(0);
      expect(enApproval!.actionKinds![key].trim().length).toBeGreaterThan(0);
    }
  });
});

function collectLeafEntries(
  obj: Record<string, unknown>,
  prefix = "",
): Array<[string, unknown]> {
  return Object.entries(obj).flatMap(([k, v]) => {
    const key = prefix ? `${prefix}.${k}` : k;
    return v && typeof v === "object" && !Array.isArray(v)
      ? collectLeafEntries(v as Record<string, unknown>, key)
      : [[key, v]];
  });
}

describe("studioAssistant i18n parity", () => {
  it("defines strictly aligned non-empty studioAssistant.* keys in zh-CN and en", () => {
    const zhRoot = (zhCN as Record<string, unknown>).studioAssistant;
    const enRoot = (en as Record<string, unknown>).studioAssistant;
    expect(zhRoot && typeof zhRoot === "object" && !Array.isArray(zhRoot)).toBe(
      true,
    );
    expect(enRoot && typeof enRoot === "object" && !Array.isArray(enRoot)).toBe(
      true,
    );

    const zhEntries = collectLeafEntries(zhRoot as Record<string, unknown>);
    const enEntries = collectLeafEntries(enRoot as Record<string, unknown>);
    const zhKeys = zhEntries.map(([k]) => k).sort();
    const enKeys = enEntries.map(([k]) => k).sort();

    expect(zhKeys).toEqual(enKeys);

    for (const [key, value] of zhEntries) {
      expect(typeof value, `zh-CN studioAssistant.${key}`).toBe("string");
      expect(
        (value as string).trim().length,
        `zh-CN studioAssistant.${key} must be non-empty`,
      ).toBeGreaterThan(0);
    }
    for (const [key, value] of enEntries) {
      expect(typeof value, `en studioAssistant.${key}`).toBe("string");
      expect(
        (value as string).trim().length,
        `en studioAssistant.${key} must be non-empty`,
      ).toBeGreaterThan(0);
    }

    const requiredKeys = [
      "title",
      "panelAria",
      "toggleAria",
      "toggleLabel",
      "close",
      "reset",
      "resetting",
      "status.idle",
      "status.running",
      "status.awaiting_approval",
      "status.error",
      "modelSwitcher.label",
      "modelSwitcher.emptyOption",
      "modelSwitcher.reasoningLabel",
      "modelSwitcher.reasoningOff",
      "modelSwitcher.switching",
      "focus.label",
      "focus.globalOption",
      "focus.chipLabel",
      "focus.clear",
      "missingKey.title",
      "missingKey.body",
      "missingKey.action",
      "empty.title",
      "empty.body",
      "empty.quickPromptsLabel",
      "messages.roleUser",
      "messages.roleAssistant",
      "messages.thinking",
      "messages.streaming",
      "tools.summary",
      "tools.summaryError",
      "tools.globalTarget",
      "snapshots.saved",
      "composer.label",
      "composer.placeholderGlobal",
      "composer.placeholderFocused",
      "composer.send",
      "composer.sending",
      "composer.stop",
      "composer.stopping",
      "errors.loadFailed",
      "errors.sendFailed",
      "errors.cancelFailed",
      "errors.resetFailed",
      "errors.dismiss",
      "errors.openSettings",
      "troubleshoot.drawerAction",
      "troubleshoot.cardAction",
      "troubleshoot.menuAction",
    ];
    for (const key of requiredKeys) {
      expect(zhKeys, `missing studioAssistant.${key}`).toContain(key);
    }

    const zhBadge = (
      zhCN as { home?: { pendingBanner?: Record<string, string> } }
    ).home?.pendingBanner?.studioAssistantApprovalBadge;
    const enBadge = (
      en as { home?: { pendingBanner?: Record<string, string> } }
    ).home?.pendingBanner?.studioAssistantApprovalBadge;
    expect(typeof zhBadge).toBe("string");
    expect(typeof enBadge).toBe("string");
    expect(zhBadge!.trim().length).toBeGreaterThan(0);
    expect(enBadge!.trim().length).toBeGreaterThan(0);
  });
});

describe("canTroubleshootFromPhase", () => {
  it("returns true only for failed, cancelled, and unsupported phases", () => {
    const enabledPhases: OnboardingPhase["phase"][] = [
      "failed",
      "cancelled",
      "unsupported",
    ];
    for (const phase of enabledPhases) {
      expect(canTroubleshootFromPhase(phase), phase).toBe(true);
    }

    const disabledPhases: Array<OnboardingPhase["phase"] | undefined> = [
      undefined,
      "importing",
      "scanning",
      "awaiting_install_plan",
      "awaiting_secrets",
      "provisioning_runtimes",
      "configuring_with_ai",
      "installing_deps",
      "launching",
      "self_healing",
      "ready",
    ];
    for (const phase of disabledPhases) {
      expect(canTroubleshootFromPhase(phase), String(phase)).toBe(false);
    }
  });
});

describe("reconcileStartedJobFromAssistant", () => {
  it("returns prev unchanged when startedJob is missing or has blank identifiers", () => {
    const prev: OnboardingJobTrackingState = {
      activeJobsByApp: { "app-other": "job-other" },
      lastJobsByApp: { "app-failed": { jobId: "job-old", phase: "failed" } },
    };

    expect(reconcileStartedJobFromAssistant(prev, null)).toBe(prev);
    expect(reconcileStartedJobFromAssistant(prev, undefined)).toBe(prev);
    expect(
      reconcileStartedJobFromAssistant(prev, { app_id: "", job_id: "job-1" }),
    ).toBe(prev);
    expect(
      reconcileStartedJobFromAssistant(prev, {
        app_id: "app-1",
        job_id: "   ",
      }),
    ).toBe(prev);
  });

  it("registers started job, clears stale terminal lastJobsByApp for that app, and preserves other apps", () => {
    const prev: OnboardingJobTrackingState = {
      activeJobsByApp: { "app-other": "job-other" },
      lastJobsByApp: {
        "app-target": { jobId: "job-old", phase: "failed" },
        "app-keep": { jobId: "job-keep", phase: "cancelled" },
      },
    };

    const next = reconcileStartedJobFromAssistant(prev, {
      app_id: "app-target",
      job_id: "job-new-123",
    });

    expect(next).not.toBe(prev);
    expect(next.activeJobsByApp).toEqual({
      "app-other": "job-other",
      "app-target": "job-new-123",
    });
    expect(next.lastJobsByApp).toEqual({
      "app-keep": { jobId: "job-keep", phase: "cancelled" },
    });

    // Idempotent repeat returns same reference
    expect(
      reconcileStartedJobFromAssistant(next, {
        app_id: "app-target",
        job_id: "job-new-123",
      }),
    ).toBe(next);
  });
});

describe("buildPendingBannerItems studio_assistant support", () => {
  it("maps studio_assistant pending approvals separately without suppressing active onboarding jobs", () => {
    const apps: AppRecord[] = [
      makeApp({ id: "app-demo", name: "Demo App", state: "importing" }),
    ];
    const approvals: PillPendingApproval[] = [
      {
        source: "studio_assistant",
        app_id: "studio",
        job_id: null,
        approval: makeApproval({
          id: "apr-studio-global",
          app_id: "studio",
          summary_zh: "安装便携 Node 运行时",
          summary_en: "Install portable Node runtime",
        }),
      },
      {
        source: "studio_assistant",
        app_id: "app-demo",
        job_id: null,
        approval: makeApproval({
          id: "apr-studio-app",
          app_id: "app-demo",
          summary_zh: "修复启动脚本",
          summary_en: "Fix launch script",
        }),
      },
    ];
    const activeJobs: OnboardingJobSnapshot[] = [
      {
        job_id: "job-demo-1",
        app_id: "app-demo",
        phase: { phase: "installing_deps" },
        logs: [],
      },
    ];

    const zhItems = buildPendingBannerItems(approvals, activeJobs, apps, "zh-CN");
    expect(zhItems).toEqual([
      {
        id: "studio_assistant_approval:studio:apr-studio-global",
        kind: "studio_assistant_approval",
        appId: "studio",
        appName: "全局",
        jobId: null,
        label: "安装便携 Node 运行时",
      },
      {
        id: "studio_assistant_approval:app-demo:apr-studio-app",
        kind: "studio_assistant_approval",
        appId: "app-demo",
        appName: "Demo App",
        jobId: null,
        label: "修复启动脚本",
      },
      {
        id: "onboarding_job:job-demo-1",
        kind: "onboarding_job",
        appId: "app-demo",
        appName: "Demo App",
        jobId: "job-demo-1",
        label: "installing_deps",
      },
    ]);

    const enItems = buildPendingBannerItems([approvals[0]], [], apps, "en");
    expect(enItems[0].appName).toBe("Global");
    expect(enItems[0].label).toBe("Install portable Node runtime");
  });
});

function makeSettingsWithAi(ai: AiConfig): Settings {
  return {
    language: "zh-CN",
    mirrorPreset: "china",
    mirrorConfig: {
      npmRegistry: null,
      pypiIndexUrl: null,
      uvPythonMirror: null,
      githubProxyPrefix: null,
    },
    ai,
    inheritSystemProxy: true,
    idleExitSecs: 0,
    trayKeepAlive: true,
    borderWidthPx: 2,
    borderVisible: true,
    downloadDir: null,
    themeMode: "warm_clay",
    pillEnabled: true,
    pillAutoHide: false,
    pillHotkey: "Ctrl+Shift+Space",
    autostartEnabled: false,
    autoTileCompanion: true,
  };
}

describe("StudioAssistant empty AI provider/model null-safety", () => {
  it("handles empty providers cleanly without throwing and reports no selectable models or configured key", () => {
    const emptyAi: AiConfig = {
      provider: "openai_compatible",
      model: "",
      baseUrl: null,
      activeProviderId: "",
      activeModelId: "",
      activeReasoningLevel: null,
      providers: [],
    };

    const normalized = normalizeAiConfigForUi(emptyAi);
    const selectableProviders = normalized.providers.filter(
      (p) => p.models.length > 0,
    );
    const selection = resolveActiveAiSelection(emptyAi);

    expect(selection).toEqual({
      provider: null,
      model: null,
      reasoningLevel: null,
    });
    expect(selectableProviders).toEqual([]);
    expect(
      hasConfiguredAiKey(makeSettingsWithAi(emptyAi), ["OPENAI_API_KEY"]),
    ).toBe(false);
  });

  it("handles a configured provider with zero models cleanly and treats key readiness as false", () => {
    const providerWithoutModels: AiConfig = {
      provider: "openai_compatible",
      model: "",
      baseUrl: "https://api.openai.com/v1",
      activeProviderId: "openai",
      activeModelId: "",
      activeReasoningLevel: null,
      providers: [
        {
          id: "openai",
          displayName: "OpenAI",
          protocol: "openai_compatible",
          baseUrl: "https://api.openai.com/v1",
          secretKeyName: "OPENAI_API_KEY",
          retryPolicy: "default_transient",
          templateId: "openai",
          models: [],
        },
      ],
    };

    const normalized = normalizeAiConfigForUi(providerWithoutModels);
    const selectableProviders = normalized.providers.filter(
      (p) => p.models.length > 0,
    );
    const selection = resolveActiveAiSelection(providerWithoutModels);

    expect(selection.provider?.id).toBe("openai");
    expect(selection.model).toBeNull();
    expect(selection.reasoningLevel).toBeNull();
    expect(selectableProviders).toEqual([]);
    expect(
      hasConfiguredAiKey(makeSettingsWithAi(providerWithoutModels), [
        "OPENAI_API_KEY",
      ]),
    ).toBe(false);
  });
});
