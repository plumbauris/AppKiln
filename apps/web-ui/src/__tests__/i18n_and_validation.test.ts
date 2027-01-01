import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import {
  getDefaultModelForProvider,
  getFictilRootValidationError,
  isValidAsciiRootPath,
  validateCustomSecretPair,
  validateImportSource,
} from "../lib/fictilApi";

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

  it("includes all required M1 namespaces in both locales", () => {
    const zhKeys = collectKeys(zhCN);
    const enKeys = collectKeys(en);
    for (const prefix of [
      "apps.",
      "import.",
      "onboarding.",
      "approval.",
      "secrets.",
      "aiSettings.",
    ]) {
      expect(
        zhKeys.some((k) => k.startsWith(prefix)),
        `zh-CN missing ${prefix}`,
      ).toBe(true);
      expect(
        enKeys.some((k) => k.startsWith(prefix)),
        `en missing ${prefix}`,
      ).toBe(true);
    }
  });
});

describe("FictilRoot client-side ASCII validation", () => {
  it("rejects Chinese characters and spaces, accepts short ASCII paths", () => {
    expect(isValidAsciiRootPath("D:\\软陶\\Fictil")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App Fictil")).toBe(false);
    expect(isValidAsciiRootPath("D:\\Fictil")).toBe(true);
    expect(isValidAsciiRootPath("D:/Fictil")).toBe(true);
    expect(isValidAsciiRootPath("\\\\?\\D:\\Fictil")).toBe(true);
  });

  it("rejects empty paths, tabs, control chars, and paths over 120 chars", () => {
    expect(isValidAsciiRootPath("")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App\tFictil")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App\nFictil")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App\x01Fictil")).toBe(false);
    expect(isValidAsciiRootPath("D:\\App\x7fFictil")).toBe(false);
    expect(isValidAsciiRootPath(`D:\\${"a".repeat(117)}`)).toBe(true);
    expect(isValidAsciiRootPath(`D:\\${"a".repeat(118)}`)).toBe(false);
  });

  it("rejects relative paths, drive-relative paths, UNC paths, '..', and Windows-invalid chars", () => {
    for (const rel of ["Fictil", "D:foo", "\\Fictil", "\\\\server\\share\\Fictil"]) {
      expect(getFictilRootValidationError(rel), rel).toBe("not_absolute");
      expect(isValidAsciiRootPath(rel), rel).toBe(false);
    }

    for (const bad of [
      "D:\\Fictil\\..\\Other",
      "D:\\App<Fictil>",
      'D:\\App"Fictil',
      "D:\\App|Fictil",
      "D:\\App?Fictil",
      "D:\\App*Fictil",
      "D:\\App:Fictil",
    ]) {
      expect(getFictilRootValidationError(bad), bad).toBe("invalid_chars");
      expect(isValidAsciiRootPath(bad), bad).toBe(false);
    }
  });
});

describe("validateImportSource", () => {
  it("accepts safe git URLs (https, http://127.0.0.1, local file://)", () => {
    expect(validateImportSource("git", "https://github.com/org/repo.git")).toBeNull();
    expect(validateImportSource("git", "http://127.0.0.1:8080/repo.git")).toBeNull();
    expect(validateImportSource("git", "file:///D:/repos/demo")).toBeNull();
    expect(validateImportSource("git", "file://localhost/D:/repos/demo")).toBeNull();
  });

  it("rejects unsafe git URLs, flag injection, whitespace, and non-loopback http", () => {
    expect(validateImportSource("git", "")).toBe("empty_url");
    expect(validateImportSource("git", "   ")).toBe("empty_url");
    expect(validateImportSource("git", "-u https://github.com/org/repo.git")).toBe(
      "git_flag_injection",
    );
    expect(validateImportSource("git", "https://github.com/org/repo name.git")).toBe(
      "whitespace_in_url",
    );
    expect(validateImportSource("git", "https://github.com/org/repo\t.git")).toBe(
      "whitespace_in_url",
    );
    expect(validateImportSource("git", "ext::sh -c calc")).toBe("whitespace_in_url");
    expect(validateImportSource("git", "ext::cmd")).toBe("forbidden_git_syntax");
    expect(validateImportSource("git", "https://github.com/org/r?--upload-pack=x")).toBe(
      "forbidden_git_syntax",
    );
    expect(validateImportSource("git", "https://user:pass@github.com/org/repo.git")).toBe(
      "embedded_credentials",
    );
    expect(validateImportSource("git", "https://github.com:notaport/org/repo.git")).toBe(
      "invalid_git_port",
    );
    expect(validateImportSource("git", "http://example.com/repo.git")).toBe(
      "http_non_loopback",
    );
    expect(validateImportSource("git", "ssh://git@github.com/org/repo.git")).toBe(
      "unsupported_git_scheme",
    );
    expect(validateImportSource("git", "git@github.com:org/repo.git")).toBe(
      "unsupported_git_scheme",
    );
    expect(validateImportSource("git", "file://server/share/repo")).toBe("invalid_file_url");
    expect(validateImportSource("git", "file:///")).toBe("invalid_file_url");
    expect(validateImportSource("git", "file:///-flag")).toBe("invalid_file_url");
    expect(validateImportSource("git", "https://github.com/org\\repo")).toBe(
      "unsupported_git_scheme",
    );
  });

  it("validates local folder, zip archive, and template sources", () => {
    expect(validateImportSource("local_dir", "D:\\fixtures\\hello")).toBeNull();
    expect(validateImportSource("local_dir", "")).toBe("empty_path");
    expect(validateImportSource("local_dir", "D:\\bad\x00path")).toBe("path_nul_or_control");

    expect(validateImportSource("zip", "D:\\fixtures\\demo.zip")).toBeNull();
    expect(validateImportSource("zip", "D:\\fixtures\\DEMO.ZIP")).toBeNull();
    expect(validateImportSource("zip", "")).toBe("empty_path");
    expect(validateImportSource("zip", "D:\\fixtures\\demo.tar.gz")).toBe("not_zip");

    expect(validateImportSource("template", "blank-web-vite")).toBeNull();
    expect(validateImportSource("template", "  ")).toBe("empty_template");
  });
});

describe("Round 1 validation & provider defaults helpers", () => {
  it("returns provider-specific default models", () => {
    expect(getDefaultModelForProvider("openai_compatible")).toBe("gpt-4o-mini");
    expect(getDefaultModelForProvider("anthropic")).toBe("claude-sonnet-4-5");
    expect(getDefaultModelForProvider("gemini")).toBe("gemini-2.5-flash");
  });

  it("validates custom secret env pairs consistently", () => {
    expect(validateCustomSecretPair("", "")).toBeNull();
    expect(validateCustomSecretPair("  ", "   ")).toBeNull();
    expect(validateCustomSecretPair("MY_KEY", "sk-123")).toBeNull();
    expect(validateCustomSecretPair("MY_KEY", "")).toBe("incomplete_custom_env");
    expect(validateCustomSecretPair("MY_KEY", "   ")).toBe("incomplete_custom_env");
    expect(validateCustomSecretPair("", "sk-123")).toBe("incomplete_custom_env");
    expect(validateCustomSecretPair("  ", "sk-123")).toBe("incomplete_custom_env");
  });
});
