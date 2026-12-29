import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import { getKilnRootValidationError, isValidAsciiRootPath } from "../lib/kilnApi";

function collectKeys(obj: Record<string, unknown>, prefix = ""): string[] {
  return Object.entries(obj).flatMap(([k, v]) => {
    const key = prefix ? `${prefix}.${k}` : k;
    return v && typeof v === "object" && !Array.isArray(v)
      ? collectKeys(v as Record<string, unknown>, key)
      : [key];
  });
}

describe("i18n bilingual parity", () => {
  it("keeps zh-CN and en translation keys strictly identical", () => {
    expect(collectKeys(zhCN).sort()).toEqual(collectKeys(en).sort());
  });
});

describe("KilnRoot client-side ASCII validation", () => {
  it("rejects Chinese characters and spaces, accepts short ASCII paths", () => {
    expect(isValidAsciiRootPath("D:\\软陶\\AppKiln")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App Kiln")).toBe(false);
    expect(isValidAsciiRootPath("D:\\AppKiln")).toBe(true);
    expect(isValidAsciiRootPath("D:/AppKiln")).toBe(true);
    expect(isValidAsciiRootPath("\\\\?\\D:\\AppKiln")).toBe(true);
  });

  it("rejects empty paths, tabs, control chars, and paths over 120 chars", () => {
    expect(isValidAsciiRootPath("")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App\tKiln")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App\nKiln")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App\x01Kiln")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App\x7fKiln")).toBe(false);
    expect(isValidAsciiRootPath(`D:\\${"a".repeat(117)}`)).toBe(true);
    expect(isValidAsciiRootPath(`D:\\${"a".repeat(118)}`)).toBe(false);
  });

  it("rejects relative paths, drive-relative paths, UNC paths, '..', and Windows-invalid chars", () => {
    for (const rel of ["AppKiln", "D:foo", "\\AppKiln", "\\\\server\\share\\AppKiln"]) {
      expect(getKilnRootValidationError(rel), rel).toBe("not_absolute");
      expect(isValidAsciiRootPath(rel), rel).toBe(false);
    }

    for (const bad of [
      "D:\\AppKiln\\..\\Other",
      "D:\\App<Kiln>",
      'D:\\App"Kiln',
      "D:\\App|Kiln",
      "D:\\App?Kiln",
      "D:\\App*Kiln",
      "D:\\App:Kiln",
    ]) {
      expect(getKilnRootValidationError(bad), bad).toBe("invalid_chars");
      expect(isValidAsciiRootPath(bad), bad).toBe(false);
    }
  });
});
