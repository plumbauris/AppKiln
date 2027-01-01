import { describe, expect, it } from "vitest";
import {
  formatToolchainBytes,
  groupToolchainsByCategory,
  validateImportSource,
} from "../lib/fictilApi";
import type { ToolchainStatus } from "../lib/fictilApi";

describe("M8-C Toolchain Pool & Portable .exe Helpers", () => {
  it("validates portable_exe source paths strictly", () => {
    expect(validateImportSource("portable_exe", "")).toBe("empty_path");
    expect(validateImportSource("portable_exe", "   ")).toBe("empty_path");
    expect(validateImportSource("portable_exe", "D:\\Tools\\demo.zip")).toBe(
      "not_exe",
    );
    expect(validateImportSource("portable_exe", "D:\\Tools\\bad<name>.exe")).toBe(
      "invalid_path_chars",
    );
    expect(validateImportSource("portable_exe", "D:\\Tools\\rg.exe")).toBeNull();
    expect(validateImportSource("portable_exe", "C:\\Windows\\System32\\CMD.EXE")).toBeNull();
  });

  it("formats toolchain disk and cache bytes cleanly", () => {
    expect(formatToolchainBytes(0)).toBe("0 B");
    expect(formatToolchainBytes(-12)).toBe("0 B");
    expect(formatToolchainBytes(512)).toBe("512 B");
    expect(formatToolchainBytes(2048)).toBe("2.0 KB");
    expect(formatToolchainBytes(5 * 1024 * 1024)).toBe("5.0 MB");
    expect(formatToolchainBytes(1.5 * 1024 * 1024 * 1024)).toBe("1.5 GB");
  });

  it("groups toolchains in canonical category order and omits empty categories", () => {
    const sample: ToolchainStatus[] = [
      {
        id: "dotnet",
        displayName: ".NET SDK",
        category: "dotnet",
        version: "8.0",
        installed: false,
        binaryPath: "D:\\Fictil\\runtimes\\dotnet\\dotnet.exe",
        diskBytes: 0,
        cacheBytes: 0,
        requiresLicenseAcceptance: false,
      },
      {
        id: "msvc",
        displayName: "MSVC + Windows SDK",
        category: "native_build",
        version: "vs17-release",
        installed: false,
        binaryPath: "D:\\Fictil\\runtimes\\msvc\\vc\\bin\\Hostx64\\x64\\cl.exe",
        diskBytes: 0,
        cacheBytes: 0,
        requiresLicenseAcceptance: true,
        licenseUrl: "https://visualstudio.microsoft.com/license-terms/vs2022-ga-community/",
      },
      {
        id: "go",
        displayName: "Go",
        category: "go",
        version: "1.24.2",
        installed: true,
        installedVersion: "1.24.2",
        binaryPath: "D:\\Fictil\\runtimes\\go\\bin\\go.exe",
        diskBytes: 120_000_000,
        cacheBytes: 40_000_000,
        requiresLicenseAcceptance: false,
      },
    ];

    const grouped = groupToolchainsByCategory(sample);
    expect(grouped.map((g) => g.category)).toEqual([
      "go",
      "native_build",
      "dotnet",
    ]);
    expect(grouped[0].items[0].id).toBe("go");
    expect(grouped[1].items[0].requiresLicenseAcceptance).toBe(true);
  });
});
