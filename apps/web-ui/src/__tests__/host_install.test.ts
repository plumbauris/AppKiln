import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import {
  computeStorageCategoryBytes,
  detectShortcutPresence,
  formatBytes,
} from "../lib/fictilApi";
import type { StorageBreakdown } from "../lib/fictilApi";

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
      "C:\\Users\\alice\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Fictil\\App.lnk";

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
    expect(detectShortcutPresence(["D:\\tmp\\Programs\\Fictil\\MyApp.lnk"])).toEqual({
      hasDesktop: false,
      hasStartMenu: true,
    });
    expect(
      detectShortcutPresence([
        "C:\\Users\\desktop-user\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Fictil\\App.lnk",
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
      detectShortcutPresence(["C:\\Users\\desktop\\Start Menu\\Programs\\Fictil\\App.lnk"]),
    ).toEqual({
      hasDesktop: false,
      hasStartMenu: true,
    });
  });
});

describe("computeStorageCategoryBytes", () => {
  it("subtracts per-app temp_bytes from sandboxes_total_bytes so slices never double-count", () => {
    const usage: StorageBreakdown = {
      total_bytes: 1000,
      pnpm_store_bytes: 200,
      uv_cache_bytes: 100,
      uv_python_bytes: 150,
      runtimes_bytes: 120,
      // Includes app-a temp (100) + app-b temp (80) = 180 alongside non-temp sandbox data (170).
      sandboxes_total_bytes: 350,
      // Includes root temp (50) + app-a temp (100) + app-b temp (80) = 230.
      temp_bytes: 230,
      per_app_bytes: [
        { app_id: "app-a", total_bytes: 220, temp_bytes: 100 },
        { app_id: "app-b", total_bytes: 130, temp_bytes: 80 },
      ],
    };

    const categories = computeStorageCategoryBytes(usage);
    expect(categories).toEqual({
      pnpm_store_bytes: 200,
      uv_cache_bytes: 100,
      uv_python_bytes: 150,
      runtimes_bytes: 120,
      sandboxes_total_bytes: 170,
      temp_bytes: 230,
    });
    const sum = Object.values(categories).reduce((acc, v) => acc + v, 0);
    expect(sum).toBe(970);
    expect(sum).toBeLessThanOrEqual(usage.total_bytes);
  });

  it("clamps sandboxes bytes at zero and normalizes negative or non-finite values", () => {
    const usage: StorageBreakdown = {
      total_bytes: 500,
      pnpm_store_bytes: -10,
      uv_cache_bytes: Number.NaN,
      uv_python_bytes: 0,
      runtimes_bytes: Number.POSITIVE_INFINITY,
      sandboxes_total_bytes: 100,
      temp_bytes: 200,
      per_app_bytes: [
        { app_id: "app-a", total_bytes: 100, temp_bytes: 150 },
        { app_id: "app-b", total_bytes: 0, temp_bytes: -20 },
      ],
    };

    expect(computeStorageCategoryBytes(usage)).toEqual({
      pnpm_store_bytes: 0,
      uv_cache_bytes: 0,
      uv_python_bytes: 0,
      runtimes_bytes: 0,
      sandboxes_total_bytes: 0,
      temp_bytes: 200,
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
    expect(zhCN.apps.actions.retryUninstall.trim().length).toBeGreaterThan(0);
    expect(en.apps.actions.retryUninstall.trim().length).toBeGreaterThan(0);
  });
});
