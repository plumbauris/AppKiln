import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import { detectShortcutPresence, formatBytes } from "../lib/kilnApi";

function collectKeys(obj: Record<string, unknown>, prefix = ""): string[] {
  return Object.entries(obj).flatMap(([k, v]) => {
    const key = prefix ? `${prefix}.${k}` : k;
    return v && typeof v === "object" && !Array.isArray(v)
      ? collectKeys(v as Record<string, unknown>, key)
      : [key];
  });
}

describe("formatBytes", () => {
  it("formats zero, bytes, KB, MB, and GB deterministically", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(1048576 * 42.3)).toBe("42.3 MB");
    expect(formatBytes(1073741824 * 1.25)).toBe("1.25 GB");
  });

  it("handles exact unit boundaries and trailing zeros without losing digits", () => {
    expect(formatBytes(1024)).toBe("1 KB");
    expect(formatBytes(1024 * 1024 * 10)).toBe("10 MB");
    expect(formatBytes(1024 * 1024 * 10.2)).toBe("10.2 MB");
    expect(formatBytes(1023.9)).toBe("1 KB");
    expect(formatBytes(1024 * 1023.999)).toBe("1 MB");
  });

  it("treats negative, NaN, and non-finite inputs cleanly as 0 B", () => {
    expect(formatBytes(-1)).toBe("0 B");
    expect(formatBytes(-1024 * 1024)).toBe("0 B");
    expect(formatBytes(Number.NaN)).toBe("0 B");
    expect(formatBytes(Number.POSITIVE_INFINITY)).toBe("0 B");
    expect(formatBytes(Number.NEGATIVE_INFINITY)).toBe("0 B");
  });
});

describe("detectShortcutPresence", () => {
  it("returns false for both flags when the list is empty or blank", () => {
    expect(detectShortcutPresence([])).toEqual({
      hasDesktop: false,
      hasStartMenu: false,
    });
    expect(detectShortcutPresence(["", "   "])).toEqual({
      hasDesktop: false,
      hasStartMenu: false,
    });
  });

  it("recognizes standard Windows Desktop and Start Menu shortcut paths", () => {
    const desktopPath = "C:\\Users\\alice\\Desktop\\App.lnk";
    const startMenuPath =
      "C:\\Users\\alice\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\AppKiln\\App.lnk";

    expect(detectShortcutPresence([desktopPath])).toEqual({
      hasDesktop: true,
      hasStartMenu: false,
    });
    expect(detectShortcutPresence([startMenuPath])).toEqual({
      hasDesktop: false,
      hasStartMenu: true,
    });
    expect(detectShortcutPresence([desktopPath, startMenuPath])).toEqual({
      hasDesktop: true,
      hasStartMenu: true,
    });
  });

  it("handles forward slashes, custom roots, and avoids misclassifying Desktop usernames", () => {
    expect(detectShortcutPresence(["D:/CustomDesktop/MyApp.lnk"])).toEqual({
      hasDesktop: true,
      hasStartMenu: false,
    });
    expect(detectShortcutPresence(["D:\\tmp\\custom-desktop\\MyApp.lnk"])).toEqual({
      hasDesktop: true,
      hasStartMenu: false,
    });
    expect(detectShortcutPresence(["D:\\tmp\\start-menu\\MyApp.lnk"])).toEqual({
      hasDesktop: false,
      hasStartMenu: true,
    });
    expect(detectShortcutPresence(["D:\\tmp\\StartMenu\\MyApp.lnk"])).toEqual({
      hasDesktop: false,
      hasStartMenu: true,
    });
    expect(detectShortcutPresence(["D:\\tmp\\Programs\\AppKiln\\MyApp.lnk"])).toEqual({
      hasDesktop: false,
      hasStartMenu: true,
    });
    expect(
      detectShortcutPresence([
        "C:\\Users\\desktop-user\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\AppKiln\\App.lnk",
      ]),
    ).toEqual({
      hasDesktop: false,
      hasStartMenu: true,
    });
    expect(detectShortcutPresence(["C:\\Users\\desktop\\other\\App.lnk"])).toEqual({
      hasDesktop: true,
      hasStartMenu: false,
    });
    expect(
      detectShortcutPresence(["C:\\Users\\desktop\\Start Menu\\Programs\\AppKiln\\App.lnk"]),
    ).toEqual({
      hasDesktop: false,
      hasStartMenu: true,
    });
  });
});

describe("M3 i18n namespaces", () => {
  it("includes install, uninstall, diskSaver, and apps.state keys in both locales", () => {
    const zhKeys = collectKeys(zhCN);
    const enKeys = collectKeys(en);
    for (const prefix of ["install.", "uninstall.", "diskSaver.", "apps.state."]) {
      expect(
        zhKeys.some((k) => k.startsWith(prefix)),
        `zh-CN missing ${prefix}`,
      ).toBe(true);
      expect(
        enKeys.some((k) => k.startsWith(prefix)),
        `en missing ${prefix}`,
      ).toBe(true);
    }
    expect(zhKeys.sort()).toEqual(enKeys.sort());
  });
});
