import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import {
  buildStudioQuickPrompts,
  buildTroubleshootPrompt,
  isHighRiskApproval,
  shouldSubmitAssistantComposer,
  shouldToggleStudioAssistantShortcut,
} from "../lib/studioAssistant";
import type { ShortcutEventLike } from "../lib/studioAssistant";
import type { AppRecord, ApprovalRequest } from "../lib/kilnApi";

function makeApp(
  overrides: Partial<AppRecord> & { id: string; name: string },
): AppRecord {
  return {
    state: "installed",
    kind: "web",
    sandboxPath: `D:\\Kiln\\sandboxes\\${overrides.id}`,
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
              sel.includes("data-kiln-hotkey-recording") ? {} : null,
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
  it("defines non-empty approval.singleConfirmNotice in both zh-CN and en", () => {
    const zhNotice = (zhCN as { approval?: Record<string, string> }).approval
      ?.singleConfirmNotice;
    const enNotice = (en as { approval?: Record<string, string> }).approval
      ?.singleConfirmNotice;
    expect(typeof zhNotice).toBe("string");
    expect(typeof enNotice).toBe("string");
    expect(zhNotice!.trim().length).toBeGreaterThan(0);
    expect(enNotice!.trim().length).toBeGreaterThan(0);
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
    ];
    for (const key of requiredKeys) {
      expect(zhKeys, `missing studioAssistant.${key}`).toContain(key);
    }
  });
});
