import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import { normalizeDomainPatternInput } from "../lib/fictilApi";

function collectLeafKeys(obj: unknown, prefix = ""): string[] {
  if (typeof obj !== "object" || obj === null || Array.isArray(obj)) {
    return prefix ? [prefix] : [];
  }
  const out: string[] = [];
  for (const [key, val] of Object.entries(obj)) {
    const next = prefix ? `${prefix}.${key}` : key;
    if (typeof val === "object" && val !== null && !Array.isArray(val)) {
      out.push(...collectLeafKeys(val, next));
    } else {
      out.push(next);
    }
  }
  return out.sort();
}

describe("M8-B Security i18n parity & domain validation", () => {
  it("keeps zh-CN.json and en.json strictly key-aligned across all sections including security", () => {
    const zhKeys = collectLeafKeys(zhCN);
    const enKeys = collectLeafKeys(en);
    expect(zhKeys).toEqual(enKeys);
    expect(zhKeys.filter((k) => k.startsWith("security.")).length).toBeGreaterThanOrEqual(45);
  });

  it("normalizes valid domain patterns and rejects unsafe URL/port/path inputs", () => {
    expect(normalizeDomainPatternInput("  API.OpenAI.COM.  ")).toBe("api.openai.com");
    expect(normalizeDomainPatternInput("*.GitHub.com")).toBe("*.github.com");
    expect(normalizeDomainPatternInput("sub.domain.example.co.uk")).toBe(
      "sub.domain.example.co.uk",
    );

    expect(normalizeDomainPatternInput("")).toBeNull();
    expect(normalizeDomainPatternInput("https://api.openai.com")).toBeNull();
    expect(normalizeDomainPatternInput("api.openai.com:443")).toBeNull();
    expect(normalizeDomainPatternInput("api.openai.com/v1")).toBeNull();
    expect(normalizeDomainPatternInput("*.com")).toBeNull();
    expect(normalizeDomainPatternInput("bad host.com")).toBeNull();
  });
});
