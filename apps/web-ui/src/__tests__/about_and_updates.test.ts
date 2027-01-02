import { describe, expect, it } from "vitest";
import en from "../i18n/locales/en.json";
import zhCN from "../i18n/locales/zh-CN.json";
import {
  buildDiagnosticsSummary,
  formatByteProgress,
  hasActionableUpdate,
  parseInlineMarkdown,
  parseReleaseNotes,
  parseRunningAppsInstallError,
  selectLocalizedReleaseNotes,
  shouldPollUpdateState,
} from "../lib/about";
import type { SettingsSection } from "../lib/homeView";
import type {
  AppMeta,
  DaemonStatus,
  RuntimeStatus,
  Settings,
  UpdateReleaseInfo,
  UpdateStateSnapshot,
} from "../lib/fictilApi";

function collectLeafEntries(
  obj: Record<string, unknown>,
  prefix = "",
): Array<[string, unknown]> {
  return Object.entries(obj).flatMap(([key, value]) => {
    const path = prefix ? `${prefix}.${key}` : key;
    if (value && typeof value === "object" && !Array.isArray(value)) {
      return collectLeafEntries(value as Record<string, unknown>, path);
    }
    return [[path, value]];
  });
}

function makeRelease(
  overrides: Partial<UpdateReleaseInfo> = {},
): UpdateReleaseInfo {
  return {
    version: "0.2.0",
    tagName: "v0.2.0",
    name: "Fictil 0.2.0",
    notes: "Bug fixes and polish.",
    publishedAt: "2027-01-01T08:00:00Z",
    htmlUrl: "https://github.com/plumbauris/Fictil/releases/tag/v0.2.0",
    isPrerelease: false,
    installerAsset: {
      name: "Fictil_0.2.0_x64-setup.exe",
      sizeBytes: 18_454_938,
      hasChecksumAnchor: true,
    },
    ...overrides,
  };
}

function makeUpdateState(
  overrides: Partial<UpdateStateSnapshot> = {},
): UpdateStateSnapshot {
  return {
    currentVersion: "0.1.0",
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

function makeMeta(overrides: Partial<AppMeta> = {}): AppMeta {
  return {
    appName: "Fictil",
    version: "0.1.0",
    buildArch: "x86_64",
    osPlatform: "windows",
    license: "Apache-2.0",
    repoUrl: "https://github.com/plumbauris/Fictil",
    releasesUrl: "https://github.com/plumbauris/Fictil/releases",
    issuesUrl: "https://github.com/plumbauris/Fictil/issues",
    licenseUrl: "https://github.com/plumbauris/Fictil/blob/main/LICENSE",
    ...overrides,
  };
}

function makeSettings(overrides: Partial<Settings> = {}): Settings {
  return {
    language: "zh-CN",
    mirrorPreset: "china",
    mirrorConfig: {
      npmRegistry: "https://user:supersecret@mirror.example.com",
      pypiIndexUrl: null,
      uvPythonMirror: null,
      githubProxyPrefix: "https://proxy-token-secret.example.com/",
    },
    ai: {
      provider: "openai_compatible",
      model: "gpt-4o-mini",
      baseUrl: "https://sk-private-gateway.example.com/v1",
      activeProviderId: "openai",
      activeModelId: "gpt-4o-mini",
      providers: [
        {
          id: "openai",
          displayName: "OpenAI",
          protocol: "openai_compatible",
          baseUrl: "https://sk-private-gateway.example.com/v1",
          secretKeyName: "OPENAI_API_KEY",
          retryPolicy: "default_transient",
          templateId: "openai",
          models: [],
        },
      ],
    },
    inheritSystemProxy: true,
    idleExitSecs: 1800,
    trayKeepAlive: true,
    borderWidthPx: 2,
    borderVisible: true,
    downloadDir: "C:\\Users\\AlicePrivate\\Downloads",
    themeMode: "wallpaper_dynamic",
    pillEnabled: true,
    pillAutoHide: false,
    pillHotkey: "Alt+Shift+K",
    autostartEnabled: false,
    autoTileCompanion: true,
    autoUpdateEnabled: true,
    updateChannel: "preview",
    skippedUpdateVersion: null,
    ...overrides,
  };
}

describe("SettingsSection includes about", () => {
  it("accepts about as a valid SettingsSection value", () => {
    const section: SettingsSection = "about";
    expect(section).toBe("about");
  });
});

describe("hasActionableUpdate", () => {
  it("returns false for null or non-actionable statuses", () => {
    expect(hasActionableUpdate(null)).toBe(false);
    for (const status of [
      "idle",
      "checking",
      "up_to_date",
      "downloading",
      "error",
    ] as const) {
      expect(
        hasActionableUpdate(
          makeUpdateState({ status, availableRelease: makeRelease() }),
        ),
        status,
      ).toBe(false);
    }
  });

  it("returns true for available and ready_to_install when unskipped with release info", () => {
    expect(
      hasActionableUpdate(
        makeUpdateState({
          status: "available",
          availableRelease: makeRelease({ version: "0.2.0" }),
          skippedVersion: null,
        }),
      ),
    ).toBe(true);
    expect(
      hasActionableUpdate(
        makeUpdateState({
          status: "ready_to_install",
          availableRelease: makeRelease({ version: "0.2.0" }),
          skippedVersion: "0.1.9",
        }),
      ),
    ).toBe(true);
  });

  it("returns false when release is missing or matches skippedVersion", () => {
    expect(
      hasActionableUpdate(
        makeUpdateState({ status: "available", availableRelease: null }),
      ),
    ).toBe(false);
    expect(
      hasActionableUpdate(
        makeUpdateState({
          status: "ready_to_install",
          availableRelease: null,
        }),
      ),
    ).toBe(false);
    expect(
      hasActionableUpdate(
        makeUpdateState({
          status: "available",
          availableRelease: makeRelease({ version: "0.2.0" }),
          skippedVersion: "0.2.0",
        }),
      ),
    ).toBe(false);
    expect(
      hasActionableUpdate(
        makeUpdateState({
          status: "ready_to_install",
          availableRelease: makeRelease({ version: "0.2.0-beta.1" }),
          skippedVersion: "0.2.0-beta.1",
        }),
      ),
    ).toBe(false);
  });
});

describe("shouldPollUpdateState", () => {
  it("returns true only while checking or downloading", () => {
    expect(shouldPollUpdateState(null)).toBe(false);
    expect(shouldPollUpdateState(makeUpdateState({ status: "checking" }))).toBe(
      true,
    );
    expect(
      shouldPollUpdateState(makeUpdateState({ status: "downloading" })),
    ).toBe(true);
    for (const status of [
      "idle",
      "up_to_date",
      "available",
      "ready_to_install",
      "error",
    ] as const) {
      expect(shouldPollUpdateState(makeUpdateState({ status })), status).toBe(
        false,
      );
    }
  });
});

describe("parseRunningAppsInstallError", () => {
  it("parses bare and RPC-wrapped RUNNING_APPS_CONFIRM_REQUIRED errors", () => {
    expect(
      parseRunningAppsInstallError(
        "RUNNING_APPS_CONFIRM_REQUIRED:2:Flatnotes,Omni-Tools",
      ),
    ).toEqual({
      count: 2,
      names: ["Flatnotes", "Omni-Tools"],
    });

    expect(
      parseRunningAppsInstallError(
        "RPC 'install_downloaded_update' failed: RPC error -32600: RUNNING_APPS_CONFIRM_REQUIRED:2:Flatnotes,Omni-Tools",
      ),
    ).toEqual({
      count: 2,
      names: ["Flatnotes", "Omni-Tools"],
    });

    expect(
      parseRunningAppsInstallError(
        "RUNNING_APPS_CONFIRM_REQUIRED:1: My Local App ",
      ),
    ).toEqual({
      count: 1,
      names: ["My Local App"],
    });
  });

  it("returns null for unrelated or malformed errors", () => {
    expect(parseRunningAppsInstallError("")).toBeNull();
    expect(parseRunningAppsInstallError("network timeout")).toBeNull();
    expect(
      parseRunningAppsInstallError("RUNNING_APPS_CONFIRM_REQUIRED:notanumber:a"),
    ).toBeNull();
  });
});

describe("buildDiagnosticsSummary", () => {
  it("includes safe environment diagnostics and strips paths, secrets, and credentials", () => {
    const status: DaemonStatus = {
      pid: 4321,
      gateway_port: 49152,
      pac_url: "http://127.0.0.1:49152/pac?secret=pac-leak",
      fictil_root: "D:\\Users\\AlicePrivate\\Fictil",
      active_clients: 2,
      running_apps: ["flatnotes"],
    };
    const runtimes: RuntimeStatus[] = [
      {
        kind: "node",
        version: "22.14.0",
        installed: true,
        installed_version: "22.14.0",
        binary_path: "D:\\Users\\AlicePrivate\\Fictil\\runtimes\\node\\node.exe",
      },
      {
        kind: "uv",
        version: "0.6.0",
        installed: false,
        installed_version: null,
        binary_path: "D:\\Users\\AlicePrivate\\Fictil\\runtimes\\uv\\uv.exe",
      },
    ];
    const summary = buildDiagnosticsSummary({
      appMeta: makeMeta(),
      updateState: makeUpdateState({
        channel: "preview",
        autoUpdateEnabled: true,
        status: "up_to_date",
      }),
      settings: makeSettings(),
      status,
      runtimes,
      appCount: 4,
      runningAppCount: 1,
    });

    expect(summary).toContain("Fictil");
    expect(summary).toContain("0.1.0");
    expect(summary).toContain("preview");
    expect(summary).toContain("windows");
    expect(summary).toContain("x86_64");
    expect(summary).toContain("Apache-2.0");
    expect(summary).toContain("running");
    expect(summary).toContain("49152");
    expect(summary).toContain("D:");
    expect(summary).toContain("node");
    expect(summary).toContain("22.14.0");
    expect(summary).toContain("4");
    expect(summary).toContain("1");

    // Must never leak full personal paths, secret key names, API URLs, or proxy credentials
    expect(summary).not.toContain("AlicePrivate");
    expect(summary).not.toContain("\\Fictil");
    expect(summary).not.toContain("node.exe");
    expect(summary).not.toContain("OPENAI_API_KEY");
    expect(summary).not.toContain("supersecret");
    expect(summary).not.toContain("proxy-token-secret");
    expect(summary).not.toContain("sk-private-gateway");
    expect(summary).not.toContain("pac-leak");
    expect(summary).not.toContain("Downloads");
  });

  it("handles null appMeta, null updateState, and unconfigured FictilRoot cleanly", () => {
    const summary = buildDiagnosticsSummary({
      appMeta: null,
      updateState: null,
      settings: makeSettings({ autoUpdateEnabled: false, updateChannel: "stable" }),
      status: {
        pid: 0,
        gateway_port: 0,
        pac_url: "",
        fictil_root: null,
        active_clients: 0,
        running_apps: [],
      },
      runtimes: [],
      appCount: 0,
      runningAppCount: 0,
    });

    expect(summary).toContain("Fictil");
    expect(summary).toContain("stable");
    expect(summary).toContain("not configured");
    expect(summary).toContain("off");
  });
});

describe("formatByteProgress", () => {
  it("formats MB progress with known and unknown totals", () => {
    expect(formatByteProgress(7.4 * 1024 * 1024, 17.6 * 1024 * 1024)).toBe(
      "7.4 / 17.6 MB",
    );
    expect(formatByteProgress(4.2 * 1024 * 1024, null)).toBe("4.2 MB");
    expect(formatByteProgress(0.5 * 1024 * 1024, 17.6 * 1024 * 1024)).toBe(
      "0.5 / 17.6 MB",
    );
  });

  it("formats KB values cleanly when below 1 MB", () => {
    expect(formatByteProgress(512 * 1024, null)).toBe("512 KB");
    expect(formatByteProgress(256 * 1024, 512 * 1024)).toBe("256 / 512 KB");
    expect(formatByteProgress(0, null)).toBe("0 KB");
  });
});

describe("about, updateBanner, and mirror preset i18n parity", () => {
  it("keeps zh-CN and en keys strictly identical with no empty leaf values", () => {
    const zhEntries = collectLeafEntries(zhCN);
    const enEntries = collectLeafEntries(en);

    expect(zhEntries.map(([k]) => k).sort()).toEqual(
      enEntries.map(([k]) => k).sort(),
    );

    for (const [key, value] of zhEntries) {
      expect(typeof value, `zh-CN ${key}`).toBe("string");
      expect(String(value).trim().length, `zh-CN ${key} empty`).toBeGreaterThan(
        0,
      );
    }
    for (const [key, value] of enEntries) {
      expect(typeof value, `en ${key}`).toBe("string");
      expect(String(value).trim().length, `en ${key} empty`).toBeGreaterThan(0);
    }
  });

  it("includes about, settings.sections.about, and home.updateBanner namespaces", () => {
    const zhKeys = collectLeafEntries(zhCN).map(([k]) => k);
    for (const prefix of [
      "about.",
      "settings.sections.about.",
      "home.updateBanner.",
    ]) {
      expect(
        zhKeys.some((k) => k.startsWith(prefix)),
        `missing ${prefix}`,
      ).toBe(true);
    }
    expect(zhKeys).toContain("settings.updateAvailableAria");
  });

  it("localizes mirror preset labels cleanly in zh-CN without leftover English names", () => {
    expect(zhCN.dashboard.prefs.global).toBe("全球官方源");
    expect(zhCN.dashboard.prefs.china).toBe("国内镜像");
    expect(zhCN.wizard.network.globalTitle).toBe("全球官方源");
    expect(zhCN.wizard.network.chinaTitle).toBe("国内镜像");

    expect(zhCN.dashboard.prefs.global).not.toContain("Global");
    expect(zhCN.dashboard.prefs.china).not.toContain("China Mirrors");
    expect(zhCN.wizard.network.globalTitle).not.toContain("Global");
    expect(zhCN.wizard.network.chinaTitle).not.toContain("China Mirrors");

    expect(en.dashboard.prefs.global).toBe("Global");
    expect(en.dashboard.prefs.china).toBe("China Mirrors");
  });
});

describe("release notes localization and safe Markdown parsing", () => {
  const sampleBilingualRelease = [
    "### 中文摘要",
    "",
    "Fictil 首个 **预览版**，落地 **M6 桌面小组件（Widget Mode）**：",
    "",
    "- **单进程共享宿主（`fictil-runner --mode widget-host`）**：",
    "  - 合并共享 `WebContext` 降低常驻内存。",
    "  - 支持 [GitHub Releases](https://github.com/plumbauris/Fictil/releases) 自动更新。",
    "",
    "### English Summary",
    "",
    "Fictil's first **Preview** build introducing **M6 Desktop Widgets**:",
    "",
    "- **Shared Widget Host (`fictil-runner --mode widget-host`)**:",
    "  - Pools `WebContext` to reduce RAM usage.",
    "",
    "---",
    "",
    "### Checksums (SHA-256)",
    "",
    "```text",
    "deadbeef1234567890  Fictil_0.4.0_x64-setup.exe",
    "```",
  ].join("\n");

  it("selects only the matching locale section and strips trailing SHA-256 checksums", () => {
    const zh = selectLocalizedReleaseNotes(sampleBilingualRelease, "zh-CN");
    expect(zh).toContain("单进程共享宿主");
    expect(zh).not.toContain("中文摘要");
    expect(zh).not.toContain("English Summary");
    expect(zh).not.toContain("deadbeef1234567890");

    const enText = selectLocalizedReleaseNotes(sampleBilingualRelease, "en");
    expect(enText).toContain("Shared Widget Host");
    expect(enText).not.toContain("English Summary");
    expect(enText).not.toContain("单进程共享宿主");
    expect(enText).not.toContain("deadbeef1234567890");
  });

  it("parses nested bold + inline code, links, and 2-level nested bullet lists", () => {
    const blocks = parseReleaseNotes(sampleBilingualRelease, "zh-CN");
    expect(blocks.length).toBe(2);
    expect(blocks[0].kind).toBe("paragraph");
    expect(blocks[1].kind).toBe("list");

    if (blocks[1].kind === "list") {
      expect(blocks[1].ordered).toBe(false);
      expect(blocks[1].items).toHaveLength(1);
      const topItem = blocks[1].items[0];
      expect(topItem.inlines[0]).toEqual({
        kind: "strong",
        children: [
          { kind: "text", text: "单进程共享宿主（" },
          { kind: "code", text: "fictil-runner --mode widget-host" },
          { kind: "text", text: "）" },
        ],
      });
      expect(topItem.children).toHaveLength(2);
      expect(topItem.children[1].inlines).toEqual([
        { kind: "text", text: "支持 GitHub Releases 自动更新。" },
      ]);
    }
  });

  it("handles inline code, bold, and raw angle brackets safely as plain tokens", () => {
    const tokens = parseInlineMarkdown("Run `<script>alert(1)</script>` with **bold**.");
    expect(tokens).toEqual([
      { kind: "text", text: "Run " },
      { kind: "code", text: "<script>alert(1)</script>" },
      { kind: "text", text: " with " },
      { kind: "strong", children: [{ kind: "text", text: "bold" }] },
      { kind: "text", text: "." },
    ]);
  });
});
