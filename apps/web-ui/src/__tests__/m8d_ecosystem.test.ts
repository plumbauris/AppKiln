import { describe, expect, it } from "vitest";
import {
  basenameFromPath,
  hasAnyTriggerContext,
  validateImportSource,
} from "../lib/fictilApi";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";

function collectLeafKeys(obj: unknown, prefix = ""): string[] {
  if (!obj || typeof obj !== "object" || Array.isArray(obj)) {
    return prefix ? [prefix] : [];
  }
  const keys: string[] = [];
  for (const [k, v] of Object.entries(obj as Record<string, unknown>)) {
    const next = prefix ? `${prefix}.${k}` : k;
    if (v && typeof v === "object" && !Array.isArray(v)) {
      keys.push(...collectLeafKeys(v, next));
    } else {
      keys.push(next);
    }
  }
  return keys.sort();
}

describe("M8-D ecosystem helpers and validation", () => {
  it("validates .fictil recipe package paths strictly", () => {
    expect(
      validateImportSource("fictil_package", "D:\\Recipes\\demo.fictil"),
    ).toBeNull();
    expect(
      validateImportSource("fictil_package", "  C:/Users/me/APP.FICTIL  "),
    ).toBeNull();
    expect(validateImportSource("fictil_package", "")).toBe("empty_path");
    expect(validateImportSource("fictil_package", "   ")).toBe("empty_path");
    expect(validateImportSource("fictil_package", "D:\\Recipes\\demo.zip")).toBe(
      "not_fictil_package",
    );
    expect(
      validateImportSource("fictil_package", "D:\\Recipes\\bad*name.fictil"),
    ).toBe("invalid_path_chars");
    expect(
      validateImportSource("fictil_package", "D:\\Recipes\\bad\n.fictil"),
    ).toBe("path_nul_or_control");
  });

  it("detects trigger context presence and extracts Windows/POSIX basenames", () => {
    expect(
      hasAnyTriggerContext({ text: null, filePaths: [], hasImage: false }),
    ).toBe(false);
    expect(
      hasAnyTriggerContext({ text: "   ", filePaths: [], hasImage: false }),
    ).toBe(false);
    expect(
      hasAnyTriggerContext({ text: "hello", filePaths: [], hasImage: false }),
    ).toBe(true);
    expect(
      hasAnyTriggerContext({
        text: null,
        filePaths: ["D:\\Photos\\cat.png"],
        hasImage: false,
      }),
    ).toBe(true);
    expect(
      hasAnyTriggerContext({ text: null, filePaths: [], hasImage: true }),
    ).toBe(true);

    expect(basenameFromPath("D:\\Photos\\cat.png")).toBe("cat.png");
    expect(basenameFromPath("C:/Users/me/report.pdf/")).toBe("report.pdf");
    expect(basenameFromPath("plain.txt")).toBe("plain.txt");
  });

  it("keeps zh-CN and en locale keys strictly aligned including M8-D keys", () => {
    const zhKeys = collectLeafKeys(zhCN);
    const enKeys = collectLeafKeys(en);
    expect(zhKeys).toEqual(enKeys);
    expect(zhKeys).toContain("import.tabs.prompt");
    expect(zhKeys).toContain("import.tabs.fictil_package");
    expect(zhKeys).toContain("ecosystem.actions.exportPackage");
    expect(zhKeys).toContain("ecosystem.actions.syncUpstream");
    expect(zhKeys).toContain("ecosystem.triggers.peekClipboard");
    expect(zhKeys).toContain("security.devMode.toggleLabel");
    expect(zhKeys).toContain("security.modal.hostConfirm.confirm");
  });
});
