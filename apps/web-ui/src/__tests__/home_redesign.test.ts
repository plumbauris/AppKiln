import { describe, expect, it } from "vitest";
import {
  buildPendingBannerItems,
  classifyHomeOmniAction,
  computeAppFilterCounts,
  filterAppsByTabAndQuery,
  filterRecipesByCategoryAndQuery,
  hasConfiguredAiKey,
  matchRecipeToLibrary,
  reconcileActiveJobs,
  reconcileJobTrackingWithSummary,
} from "../lib/homeView";
import type {
  AppFilterTab,
  HomeOmniAction,
  OnboardingJobTrackingState,
  PendingBannerItem,
  RecipeLibraryMatch,
  SettingsSection,
} from "../lib/homeView";
import type {
  AppRecord,
  ApprovalRequest,
  CuratedRecipeInfo,
  OnboardingJobSnapshot,
  PillPendingApproval,
  Settings,
} from "../lib/fictilApi";

function makeApp(overrides: Partial<AppRecord> & { id: string; name: string }): AppRecord {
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

function makeRecipe(
  overrides: Partial<CuratedRecipeInfo> & { id: string; name_en: string; name_zh: string },
): CuratedRecipeInfo {
  return {
    description_zh: "示例描述",
    description_en: "Sample description",
    category: "frontend_tool",
    kind: "web",
    stack: ["react", "typescript"],
    license: "MIT",
    repo_url: `https://github.com/example/${overrides.id}`,
    requires_secrets: false,
    supports_byok_proxy: false,
    supports_static_build: true,
    ...overrides,
  };
}

function makeApproval(overrides: Partial<ApprovalRequest> = {}): ApprovalRequest {
  return {
    id: "apr-1",
    app_id: "app-1",
    action_kind: "run_command",
    title_zh: "执行安装命令",
    title_en: "Run install command",
    summary_zh: "允许执行 pnpm install",
    summary_en: "Allow running pnpm install",
    impact_zh: "将在沙箱目录安装依赖",
    impact_en: "Installs dependencies inside sandbox",
    raw_command: "pnpm install",
    ...overrides,
  };
}

function makeSettings(overrides: Partial<Settings> = {}): Settings {
  return {
    language: "zh-CN",
    mirrorPreset: "global",
    mirrorConfig: {
      npmRegistry: null,
      pypiIndexUrl: null,
      uvPythonMirror: null,
      githubProxyPrefix: null,
    },
    ai: {
      provider: "openai_compatible",
      model: "gpt-4o-mini",
      baseUrl: null,
    },
    inheritSystemProxy: true,
    idleExitSecs: 1800,
    trayKeepAlive: true,
    borderWidthPx: 2,
    borderVisible: true,
    downloadDir: null,
    themeMode: "wallpaper_dynamic",
    pillEnabled: true,
    pillAutoHide: false,
    pillHotkey: "Alt+Shift+K",
    autostartEnabled: false,
    autoTileCompanion: true,
    ...overrides,
  };
}

describe("homeView types smoke check", () => {
  it("supports exported union types", () => {
    const tab: AppFilterTab = "all";
    const section: SettingsSection = "appearance";
    const action: HomeOmniAction = { kind: "empty" };
    const match: RecipeLibraryMatch = { status: "available" };
    const banner: PendingBannerItem = {
      id: "x",
      kind: "onboarding_job",
      appId: "a",
      appName: "A",
      jobId: "j",
      label: "scanning",
    };
    expect([tab, section, action.kind, match.status, banner.kind]).toEqual([
      "all",
      "appearance",
      "empty",
      "available",
      "onboarding_job",
    ]);
  });
});

describe("classifyHomeOmniAction (Review Focus #3)", () => {
  it("classifies empty and whitespace-only input as empty", () => {
    expect(classifyHomeOmniAction("")).toEqual({ kind: "empty" });
    expect(classifyHomeOmniAction("   \t\n  ")).toEqual({ kind: "empty" });
  });

  it("classifies plain keywords as search", () => {
    expect(classifyHomeOmniAction("  flatnotes  ")).toEqual({
      kind: "search",
      query: "flatnotes",
    });
    expect(classifyHomeOmniAction("记账")).toEqual({
      kind: "search",
      query: "记账",
    });
  });

  it("classifies valid and malicious Git URLs / flags as git", () => {
    expect(classifyHomeOmniAction("https://github.com/dullage/flatnotes")).toEqual({
      kind: "git",
      url: "https://github.com/dullage/flatnotes",
      error: null,
    });
    expect(classifyHomeOmniAction("--upload-pack=evil")).toEqual({
      kind: "git",
      url: "--upload-pack=evil",
      error: "git_flag_injection",
    });
    expect(classifyHomeOmniAction("ext::cmd")).toEqual({
      kind: "git",
      url: "ext::cmd",
      error: "forbidden_git_syntax",
    });
    expect(classifyHomeOmniAction("https://github.com/org/repo name")).toEqual({
      kind: "git",
      url: "https://github.com/org/repo name",
      error: "whitespace_in_url",
    });
    expect(classifyHomeOmniAction("http://example.com/repo.git")).toEqual({
      kind: "git",
      url: "http://example.com/repo.git",
      error: "http_non_loopback",
    });
  });

  it("classifies Windows directories as local_dir and validates path errors", () => {
    expect(classifyHomeOmniAction("D:\\projects\\demo")).toEqual({
      kind: "local_dir",
      path: "D:\\projects\\demo",
      error: null,
    });
    expect(classifyHomeOmniAction("D:\\projects\\bad<dir>")).toEqual({
      kind: "local_dir",
      path: "D:\\projects\\bad<dir>",
      error: "invalid_path_chars",
    });
  });

  it("classifies local .zip paths case-insensitively as zip and validates them", () => {
    expect(classifyHomeOmniAction("  C:\\Downloads\\app.ZIP  ")).toEqual({
      kind: "zip",
      path: "C:\\Downloads\\app.ZIP",
      error: null,
    });
    expect(classifyHomeOmniAction("\\\\server\\share\\bundle.zip")).toEqual({
      kind: "zip",
      path: "\\\\server\\share\\bundle.zip",
      error: null,
    });
    expect(classifyHomeOmniAction("C:\\Downloads\\bad<name>.zip")).toEqual({
      kind: "zip",
      path: "C:\\Downloads\\bad<name>.zip",
      error: "invalid_path_chars",
    });
  });
});

describe("computeAppFilterCounts & filterAppsByTabAndQuery (Review Focus #2)", () => {
  const apps: AppRecord[] = [
    makeApp({ id: "app-installed", name: "Installed App", state: "installed" }),
    makeApp({ id: "app-draft", name: "Draft Note", state: "draft" }),
    makeApp({ id: "app-importing", name: "Importing Tool", state: "importing" }),
    makeApp({ id: "app-uninstalling", name: "Removing App", state: "uninstalling" }),
  ];
  const runningSet = new Set(["app-installed"]);

  it("counts draft and installed under ready, importing and uninstalling under pending, and runningSet under running", () => {
    expect(computeAppFilterCounts(apps, runningSet)).toEqual({
      all: 4,
      running: 1,
      ready: 2,
      pending: 2,
    });
  });

  it("filters by tab correctly including draft in ready", () => {
    expect(filterAppsByTabAndQuery(apps, runningSet, "all", "").map((a) => a.id)).toEqual([
      "app-installed",
      "app-draft",
      "app-importing",
      "app-uninstalling",
    ]);
    expect(filterAppsByTabAndQuery(apps, runningSet, "running", "").map((a) => a.id)).toEqual([
      "app-installed",
    ]);
    expect(filterAppsByTabAndQuery(apps, runningSet, "ready", "").map((a) => a.id)).toEqual([
      "app-installed",
      "app-draft",
    ]);
    expect(filterAppsByTabAndQuery(apps, runningSet, "pending", "").map((a) => a.id)).toEqual([
      "app-importing",
      "app-uninstalling",
    ]);
  });

  it("applies case-insensitive substring query on app.name and app.id after tab filtering", () => {
    expect(
      filterAppsByTabAndQuery(apps, runningSet, "ready", "draft").map((a) => a.id),
    ).toEqual(["app-draft"]);
    expect(
      filterAppsByTabAndQuery(apps, runningSet, "all", "APP-IMPORTING").map((a) => a.id),
    ).toEqual(["app-importing"]);
    expect(
      filterAppsByTabAndQuery(apps, runningSet, "running", "draft").map((a) => a.id),
    ).toEqual([]);
  });
});

describe("filterRecipesByCategoryAndQuery", () => {
  const recipes: CuratedRecipeInfo[] = [
    makeRecipe({
      id: "omni-tools",
      name_zh: "Omni-Tools 万能工具箱",
      name_en: "Omni-Tools",
      description_zh: "纯前端多功能本地工具箱",
      description_en: "Self-hosted browser toolkit",
      category: "frontend_tool",
      stack: ["react", "vite", "typescript"],
    }),
    makeRecipe({
      id: "flatnotes",
      name_zh: "Flatnotes 极简本地笔记",
      name_en: "Flatnotes",
      description_zh: "基于 Markdown 文件的本地笔记",
      description_en: "Database-free Markdown notes",
      category: "local_fullstack",
      stack: ["python", "fastapi", "vue"],
    }),
    makeRecipe({
      id: "nextchat",
      name_zh: "NextChat AI 对话客户端",
      name_en: "NextChat",
      description_zh: "支持 BYOK 代理的 AI 对话客户端",
      description_en: "AI chat web client with BYOK proxy",
      category: "ai_web",
      stack: ["nextjs", "react"],
    }),
  ];

  it("filters by category and preserves order", () => {
    expect(
      filterRecipesByCategoryAndQuery(recipes, "all", "  ").map((r) => r.id),
    ).toEqual(["omni-tools", "flatnotes", "nextchat"]);
    expect(
      filterRecipesByCategoryAndQuery(recipes, "ai_web", "").map((r) => r.id),
    ).toEqual(["nextchat"]);
  });

  it("matches case-insensitively against zh/en names, descriptions, and stack items", () => {
    expect(
      filterRecipesByCategoryAndQuery(recipes, "all", "FASTAPI").map((r) => r.id),
    ).toEqual(["flatnotes"]);
    expect(
      filterRecipesByCategoryAndQuery(recipes, "all", "万能工具箱").map((r) => r.id),
    ).toEqual(["omni-tools"]);
    expect(
      filterRecipesByCategoryAndQuery(recipes, "all", "byok").map((r) => r.id),
    ).toEqual(["nextchat"]);
    expect(
      filterRecipesByCategoryAndQuery(recipes, "frontend_tool", "react").map((r) => r.id),
    ).toEqual(["omni-tools"]);
  });
});

describe("matchRecipeToLibrary (Review Focus #4)", () => {
  const recipe = makeRecipe({
    id: "flatnotes",
    name_zh: "Flatnotes 极简本地笔记",
    name_en: "Flatnotes",
  });

  it("returns available when no non-uninstalling app matches", () => {
    const apps = [
      makeApp({ id: "fn-uninst", name: "Flatnotes", state: "uninstalling" }),
      makeApp({ id: "other", name: "Omni-Tools", state: "installed" }),
    ];
    expect(matchRecipeToLibrary(recipe, apps, {})).toEqual({ status: "available" });
  });

  it("returns in_library for draft or installed apps matched by trimmed lowercase en or zh name", () => {
    const draftApp = makeApp({
      id: "fn-draft",
      name: "  flatnotes 极简本地笔记 ",
      state: "draft",
    });
    expect(matchRecipeToLibrary(recipe, [draftApp], {})).toEqual({
      status: "in_library",
      app: draftApp,
    });
  });

  it("returns assembling when matching importing app has an active job, and incomplete when it does not", () => {
    const importingApp = makeApp({
      id: "fn-imp",
      name: "flatnotes",
      state: "importing",
    });
    expect(
      matchRecipeToLibrary(recipe, [importingApp], { "fn-imp": "job-42" }),
    ).toEqual({
      status: "assembling",
      app: importingApp,
      jobId: "job-42",
    });
    expect(matchRecipeToLibrary(recipe, [importingApp], {})).toEqual({
      status: "incomplete",
      app: importingApp,
    });
  });

  it("ranks installed > draft > importing(active) > importing(incomplete) and ignores uninstalling", () => {
    const uninstalling = makeApp({ id: "a1", name: "Flatnotes", state: "uninstalling" });
    const incomplete = makeApp({ id: "a2", name: "Flatnotes", state: "importing" });
    const assembling = makeApp({ id: "a3", name: "Flatnotes", state: "importing" });
    const draft = makeApp({ id: "a4", name: "Flatnotes", state: "draft" });
    const installed = makeApp({ id: "a5", name: "Flatnotes", state: "installed" });

    const jobs = { a3: "job-a3" };

    expect(
      matchRecipeToLibrary(recipe, [uninstalling, incomplete, assembling], jobs),
    ).toEqual({
      status: "assembling",
      app: assembling,
      jobId: "job-a3",
    });

    expect(
      matchRecipeToLibrary(recipe, [incomplete, assembling, draft], jobs),
    ).toEqual({
      status: "in_library",
      app: draft,
    });

    expect(
      matchRecipeToLibrary(recipe, [incomplete, draft, installed], jobs),
    ).toEqual({
      status: "in_library",
      app: installed,
    });
  });
});

describe("buildPendingBannerItems (Review Focus #1)", () => {
  const apps: AppRecord[] = [
    makeApp({ id: "app-onboard", name: "Flatnotes" }),
    makeApp({ id: "app-comp", name: "Omni-Tools" }),
  ];

  it("preserves companion approvals with jobId: null, orders approvals before active jobs, and deduplicates jobs with onboarding approvals", () => {
    const approvals: PillPendingApproval[] = [
      {
        source: "companion",
        app_id: "app-comp",
        job_id: null,
        approval: makeApproval({
          id: "apr-comp",
          app_id: "app-comp",
          summary_zh: "修改首页样式",
          summary_en: "Update home styles",
          raw_command: "write_file src/App.tsx",
        }),
      },
      {
        source: "onboarding",
        app_id: "app-onboard",
        job_id: "job-onboard",
        approval: makeApproval({
          id: "apr-onboard",
          app_id: "app-onboard",
          summary_zh: "",
          summary_en: "",
          raw_command: "pnpm install --frozen-lockfile",
        }),
      },
    ];

    const activeJobs: OnboardingJobSnapshot[] = [
      {
        job_id: "job-onboard",
        app_id: "app-onboard",
        phase: { phase: "installing_deps" },
        logs: [],
      },
      {
        job_id: "job-other",
        app_id: "app-unknown",
        phase: { phase: "scanning" },
        logs: [],
      },
    ];

    const items = buildPendingBannerItems(approvals, activeJobs, apps);
    expect(items).toHaveLength(3);
    expect(items[0]).toEqual({
      id: "companion_approval:app-comp:apr-comp",
      kind: "companion_approval",
      appId: "app-comp",
      appName: "Omni-Tools",
      jobId: null,
      label: "修改首页样式",
    });
    expect(items[1]).toEqual({
      id: "onboarding_approval:app-onboard:apr-onboard",
      kind: "onboarding_approval",
      appId: "app-onboard",
      appName: "Flatnotes",
      jobId: "job-onboard",
      label: "pnpm install --frozen-lockfile",
    });
    expect(items[2]).toEqual({
      id: "onboarding_job:job-other",
      kind: "onboarding_job",
      appId: "app-unknown",
      appName: "app-unknown",
      jobId: "job-other",
      label: "scanning",
    });
  });

  it("keeps an active onboarding job if the same app only has a companion approval", () => {
    const approvals: PillPendingApproval[] = [
      {
        source: "companion",
        app_id: "app-comp",
        job_id: null,
        approval: makeApproval({ id: "apr-c", app_id: "app-comp" }),
      },
    ];
    const activeJobs: OnboardingJobSnapshot[] = [
      {
        job_id: "job-comp",
        app_id: "app-comp",
        phase: { phase: "launching" },
        logs: [],
      },
    ];
    const items = buildPendingBannerItems(approvals, activeJobs, apps);
    expect(items.map((item) => item.kind)).toEqual([
      "companion_approval",
      "onboarding_job",
    ]);
  });

  it("picks summary_en in en mode and summary_zh in zh-CN mode with clean fallbacks", () => {
    const approvals: PillPendingApproval[] = [
      {
        source: "companion",
        app_id: "app-comp",
        job_id: null,
        approval: makeApproval({
          id: "apr-both",
          app_id: "app-comp",
          summary_zh: "允许修改按钮样式",
          summary_en: "Allow updating button styles",
          raw_command: "write_file src/Button.tsx",
        }),
      },
      {
        source: "onboarding",
        app_id: "app-onboard",
        job_id: "job-onboard",
        approval: makeApproval({
          id: "apr-en-blank",
          app_id: "app-onboard",
          summary_zh: "仅中文摘要",
          summary_en: "   ",
          raw_command: "uv sync",
        }),
      },
      {
        source: "companion",
        app_id: "app-comp",
        job_id: null,
        approval: makeApproval({
          id: "apr-zh-blank",
          app_id: "app-comp",
          summary_zh: "  ",
          summary_en: "English only summary",
          raw_command: "npm run build",
        }),
      },
    ];

    const enItems = buildPendingBannerItems(approvals, [], apps, "en");
    expect(enItems.map((item) => item.label)).toEqual([
      "Allow updating button styles",
      "仅中文摘要",
      "English only summary",
    ]);

    const zhItems = buildPendingBannerItems(approvals, [], apps, "zh-CN");
    expect(zhItems.map((item) => item.label)).toEqual([
      "允许修改按钮样式",
      "仅中文摘要",
      "English only summary",
    ]);
  });
});

describe("hasConfiguredAiKey (Review Focus #5)", () => {
  it("returns false when settings is null", () => {
    expect(hasConfiguredAiKey(null, ["OPENAI_API_KEY", "GEMINI_API_KEY"])).toBe(
      false,
    );
  });

  it("checks the secret key mapped to settings.ai.provider", () => {
    const openaiSettings = makeSettings({
      ai: { provider: "openai_compatible", model: "gpt-4o-mini", baseUrl: null },
    });
    const anthropicSettings = makeSettings({
      ai: { provider: "anthropic", model: "claude-sonnet-4-5", baseUrl: null },
    });
    const geminiSettings = makeSettings({
      ai: { provider: "gemini", model: "gemini-2.5-flash", baseUrl: null },
    });

    expect(hasConfiguredAiKey(openaiSettings, ["ANTHROPIC_API_KEY"])).toBe(false);
    expect(hasConfiguredAiKey(openaiSettings, ["OPENAI_API_KEY"])).toBe(true);
    expect(hasConfiguredAiKey(anthropicSettings, ["ANTHROPIC_API_KEY"])).toBe(true);
    expect(hasConfiguredAiKey(geminiSettings, ["OPENAI_API_KEY"])).toBe(false);
    expect(hasConfiguredAiKey(geminiSettings, ["GEMINI_API_KEY"])).toBe(true);
  });

  it("treats openai_compatible on loopback URLs as keyless-ready, while anthropic/gemini always require keys (Design Ruling #3)", () => {
    const ollamaLoopback = makeSettings({
      ai: {
        provider: "openai_compatible",
        model: "qwen2.5-coder:7b",
        baseUrl: "http://127.0.0.1:11434/v1",
      },
    });
    const localhostLoopback = makeSettings({
      ai: {
        provider: "openai_compatible",
        model: "llama3.2",
        baseUrl: "http://localhost:11434/v1",
      },
    });
    const ipv6Loopback = makeSettings({
      ai: {
        provider: "openai_compatible",
        model: "llama3.2",
        baseUrl: "http://[::1]:11434/v1",
      },
    });
    const anthropicLoopback = makeSettings({
      ai: {
        provider: "anthropic",
        model: "claude-sonnet-4-5",
        baseUrl: "http://127.0.0.1:8080",
      },
    });
    const geminiLoopback = makeSettings({
      ai: {
        provider: "gemini",
        model: "gemini-2.5-flash",
        baseUrl: "http://localhost:8080",
      },
    });

    expect(hasConfiguredAiKey(ollamaLoopback, [])).toBe(true);
    expect(hasConfiguredAiKey(localhostLoopback, [])).toBe(true);
    expect(hasConfiguredAiKey(ipv6Loopback, [])).toBe(true);
    expect(hasConfiguredAiKey(anthropicLoopback, [])).toBe(false);
    expect(hasConfiguredAiKey(geminiLoopback, [])).toBe(false);
    expect(hasConfiguredAiKey(anthropicLoopback, ["ANTHROPIC_API_KEY"])).toBe(true);

    // Local CLI subscription bridges are keyless-ready once a model is selected.
    for (const cliProto of ["claude_cli", "codex_cli", "gemini_cli"] as const) {
      const cliReady = makeSettings({
        ai: {
          provider: cliProto,
          model: "default",
          baseUrl: null,
        },
      });
      expect(hasConfiguredAiKey(cliReady, [])).toBe(true);
    }
  });

  it("checks the active provider profile secretKeyName when multi-provider catalog is present", () => {
    const deepseekSettings = makeSettings({
      ai: {
        provider: "openai_compatible",
        model: "deepseek-chat",
        baseUrl: "https://api.deepseek.com/v1",
        activeProviderId: "deepseek",
        activeModelId: "deepseek-chat",
        activeReasoningLevel: null,
        providers: [
          {
            id: "deepseek",
            displayName: "DeepSeek",
            protocol: "openai_compatible",
            baseUrl: "https://api.deepseek.com/v1",
            secretKeyName: "AI_PROVIDER_KEY_DEEPSEEK",
            retryPolicy: "default_transient",
            templateId: "deepseek",
            models: [
              {
                id: "deepseek-chat",
                displayName: "DeepSeek Chat",
                contextWindow: 65536,
                maxOutputTokens: 8192,
                inputs: { text: true, image: false },
                reasoningEnabled: false,
                reasoningLevels: [],
              },
            ],
          },
        ],
      },
    });

    expect(hasConfiguredAiKey(deepseekSettings, ["OPENAI_API_KEY"])).toBe(false);
    expect(hasConfiguredAiKey(deepseekSettings, ["AI_PROVIDER_KEY_DEEPSEEK"])).toBe(
      true,
    );
  });

  it("returns false when providers is empty or active provider has zero models even if key or loopback URL is set", () => {
    const emptyProviders = makeSettings({
      ai: {
        provider: "openai_compatible",
        model: "",
        baseUrl: null,
        activeProviderId: "",
        activeModelId: "",
        activeReasoningLevel: null,
        providers: [],
      },
    });
    expect(
      hasConfiguredAiKey(emptyProviders, [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
      ]),
    ).toBe(false);

    const keyWithoutModels = makeSettings({
      ai: {
        provider: "openai_compatible",
        model: "",
        baseUrl: null,
        activeProviderId: "openai",
        activeModelId: "",
        activeReasoningLevel: null,
        providers: [
          {
            id: "openai",
            displayName: "OpenAI",
            protocol: "openai_compatible",
            baseUrl: null,
            secretKeyName: "OPENAI_API_KEY",
            retryPolicy: "default_transient",
            templateId: "openai",
            models: [],
          },
        ],
      },
    });
    expect(hasConfiguredAiKey(keyWithoutModels, ["OPENAI_API_KEY"])).toBe(false);

    const loopbackWithoutModels = makeSettings({
      ai: {
        provider: "openai_compatible",
        model: "",
        baseUrl: "http://127.0.0.1:11434/v1",
        activeProviderId: "ollama",
        activeModelId: "",
        activeReasoningLevel: null,
        providers: [
          {
            id: "ollama",
            displayName: "Ollama",
            protocol: "openai_compatible",
            baseUrl: "http://127.0.0.1:11434/v1",
            secretKeyName: "AI_PROVIDER_KEY_OLLAMA",
            retryPolicy: "default_transient",
            templateId: "ollama",
            models: [],
          },
        ],
      },
    });
    expect(hasConfiguredAiKey(loopbackWithoutModels, [])).toBe(false);

    const loopbackWithModel = makeSettings({
      ai: {
        ...loopbackWithoutModels.ai,
        model: "qwen2.5-coder:7b",
        activeModelId: "qwen2.5-coder:7b",
        providers: [
          {
            ...loopbackWithoutModels.ai.providers![0],
            models: [
              {
                id: "qwen2.5-coder:7b",
                displayName: "Qwen2.5 Coder 7B",
                contextWindow: null,
                maxOutputTokens: null,
                inputs: { text: true, image: false },
                reasoningEnabled: false,
                reasoningLevels: [],
              },
            ],
          },
        ],
      },
    });
    expect(hasConfiguredAiKey(loopbackWithModel, [])).toBe(true);
  });
});

describe("reconcileActiveJobs & reconcileJobTrackingWithSummary", () => {
  it("authoritative summary drops a finished/failed background job even when app.state is still importing", () => {
    const prev = { "app-importing": "job-finished-bg" };
    const importingIds = new Set(["app-importing"]);

    expect(reconcileActiveJobs(prev, [], importingIds)).toEqual({});
    expect(
      reconcileActiveJobs(
        prev,
        [
          {
            job_id: "job-finished-bg",
            app_id: "app-importing",
            phase: { phase: "failed" },
            logs: [],
          },
        ],
        importingIds,
      ),
    ).toEqual({});
  });

  it("authoritative summary keeps existing and adds new active non-terminal jobs without unnecessary churn", () => {
    const prev = { "app-1": "job-1" };
    const activeJob: OnboardingJobSnapshot = {
      job_id: "job-1",
      app_id: "app-1",
      phase: { phase: "installing_deps" },
      logs: [],
    };
    const newJob: OnboardingJobSnapshot = {
      job_id: "job-2",
      app_id: "app-2",
      phase: { phase: "scanning" },
      logs: [],
    };

    expect(reconcileActiveJobs(prev, [activeJob])).toBe(prev);
    expect(reconcileActiveJobs(prev, [activeJob, newJob])).toEqual({
      "app-1": "job-1",
      "app-2": "job-2",
    });
  });

  it("non-authoritative fallback (summary === null) preserves importingIds and drops completed/non-importing apps", () => {
    const prev = {
      "app-importing": "job-1",
      "app-ready": "job-2",
      "app-deleted": "job-3",
    };
    const importingIds = new Set(["app-importing"]);

    expect(reconcileActiveJobs(prev, null, importingIds)).toEqual({
      "app-importing": "job-1",
    });

    const singlePrev = { "app-importing": "job-1" };
    expect(reconcileActiveJobs(singlePrev, null, importingIds)).toBe(singlePrev);
  });

  it("reconcileJobTrackingWithSummary preserves dropped jobId in lastJobsByApp while importing and clears it once ready", () => {
    const initial: OnboardingJobTrackingState = {
      activeJobsByApp: { "app-fail": "job-fail", "app-ok": "job-ok" },
      lastJobsByApp: {},
    };

    const afterBgFinish = reconcileJobTrackingWithSummary(initial, [], [
      { id: "app-fail", state: "importing" },
      { id: "app-ok", state: "draft" },
    ]);

    expect(afterBgFinish).toEqual({
      activeJobsByApp: {},
      lastJobsByApp: {
        "app-fail": { jobId: "job-fail" },
      },
    });

    const withExplicitPhase: OnboardingJobTrackingState = {
      activeJobsByApp: {},
      lastJobsByApp: {
        "app-fail": { jobId: "job-fail", phase: "unsupported" },
      },
    };
    expect(
      reconcileJobTrackingWithSummary(withExplicitPhase, [], [
        { id: "app-fail", state: "importing" },
      ]),
    ).toBe(withExplicitPhase);

    const afterRetryReady = reconcileJobTrackingWithSummary(
      withExplicitPhase,
      [],
      [{ id: "app-fail", state: "installed" }],
    );
    expect(afterRetryReady).toEqual({
      activeJobsByApp: {},
      lastJobsByApp: {},
    });
  });
});
