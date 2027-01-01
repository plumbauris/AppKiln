import { describe, expect, it } from "vitest";
import zhCN from "../i18n/locales/zh-CN.json";
import en from "../i18n/locales/en.json";
import {
  filterRecipesByCategory,
  validateImportSource,
} from "../lib/fictilApi";
import type { CuratedRecipeInfo, RecipeCategory } from "../lib/fictilApi";

const SAMPLE_RECIPES: readonly CuratedRecipeInfo[] = [
  {
    id: "omni-tools",
    name_zh: "Omni-Tools 万能工具箱",
    name_en: "Omni-Tools",
    description_zh: "纯前端多功能本地工具箱。",
    description_en: "Self-hosted browser toolkit.",
    category: "frontend_tool",
    kind: "web",
    stack: ["react", "vite", "typescript"],
    license: "MIT",
    repo_url: "https://github.com/iib0011/omni-tools",
    requires_secrets: false,
    supports_byok_proxy: false,
    supports_static_build: true,
  },
  {
    id: "nextchat",
    name_zh: "NextChat AI 对话客户端",
    name_en: "NextChat",
    description_zh: "支持 BYOK 代理的 AI 对话客户端。",
    description_en: "AI chat web client with BYOK proxy support.",
    category: "ai_web",
    kind: "web",
    stack: ["nextjs", "react", "typescript"],
    license: "MIT",
    repo_url: "https://github.com/ChatGPTNextWeb/NextChat",
    requires_secrets: true,
    supports_byok_proxy: true,
    supports_static_build: false,
  },
  {
    id: "flatnotes",
    name_zh: "Flatnotes 极简本地笔记",
    name_en: "Flatnotes",
    description_zh: "基于 Markdown 文件的本地笔记。",
    description_en: "Database-free Markdown notes.",
    category: "local_fullstack",
    kind: "web",
    stack: ["python", "fastapi", "vue"],
    license: "MIT",
    repo_url: "https://github.com/dullage/flatnotes",
    requires_secrets: false,
    supports_byok_proxy: false,
    supports_static_build: false,
  },
  {
    id: "streamlit-llm-examples",
    name_zh: "Streamlit LLM 示例集",
    name_en: "Streamlit LLM Examples",
    description_zh: "官方大语言模型交互示例应用。",
    description_en: "Official Streamlit LLM app examples.",
    category: "ai_web",
    kind: "web",
    stack: ["python", "streamlit"],
    license: "Apache-2.0",
    repo_url: "https://github.com/streamlit/llm-examples",
    requires_secrets: true,
    supports_byok_proxy: true,
    supports_static_build: false,
  },
  {
    id: "customtkinter-showcase",
    name_zh: "CustomTkinter 桌面组件演示",
    name_en: "CustomTkinter Showcase",
    description_zh: "Python 原生桌面 UI 示例应用。",
    description_en: "Modern native Python desktop GUI showcase.",
    category: "python_gui",
    kind: "native_gui",
    stack: ["python", "customtkinter", "tkinter"],
    license: "MIT",
    repo_url: "https://github.com/TomSchimansky/CustomTkinter",
    requires_secrets: false,
    supports_byok_proxy: false,
    supports_static_build: false,
  },
];

function getNestedValue(obj: Record<string, unknown>, path: string): unknown {
  return path.split(".").reduce<unknown>((acc, segment) => {
    if (acc && typeof acc === "object" && !Array.isArray(acc)) {
      return (acc as Record<string, unknown>)[segment];
    }
    return undefined;
  }, obj);
}

describe("validateImportSource for curated recipes", () => {
  it("accepts non-empty recipe IDs and rejects empty or whitespace-only values", () => {
    expect(validateImportSource("recipe", "omni-tools")).toBeNull();
    expect(validateImportSource("recipe", "  nextchat  ")).toBeNull();
    expect(validateImportSource("recipe", "")).toBe("empty_recipe");
    expect(validateImportSource("recipe", "   ")).toBe("empty_recipe");
  });
});

describe("filterRecipesByCategory", () => {
  it("returns all recipes in original order as a new array when category is 'all'", () => {
    const filtered = filterRecipesByCategory(SAMPLE_RECIPES, "all");
    expect(filtered).toEqual(SAMPLE_RECIPES);
    expect(filtered).not.toBe(SAMPLE_RECIPES);
  });

  it("filters recipes by each RecipeCategory while preserving original order", () => {
    const expectedByCategory: Record<RecipeCategory, string[]> = {
      frontend_tool: ["omni-tools"],
      local_fullstack: ["flatnotes"],
      ai_web: ["nextchat", "streamlit-llm-examples"],
      python_gui: ["customtkinter-showcase"],
    };

    for (const [category, ids] of Object.entries(expectedByCategory) as [
      RecipeCategory,
      string[],
    ][]) {
      const filtered = filterRecipesByCategory(SAMPLE_RECIPES, category);
      expect(filtered.map((item) => item.id), category).toEqual(ids);
    }
  });

  it("returns an empty array when given no recipes", () => {
    expect(filterRecipesByCategory([], "all")).toEqual([]);
    expect(filterRecipesByCategory([], "ai_web")).toEqual([]);
  });
});

describe("curated recipe bilingual locale keys", () => {
  const REQUIRED_KEYS = [
    "import.tabs.recipe",
    "import.fields.recipeLabel",
    "import.fields.recipeHint",
    "import.fields.recipeCategoryLabel",
    "import.fields.recipeLoading",
    "import.fields.recipeEmpty",
    "import.fields.recipeEmptyCategory",
    "import.fields.recipeLoadError",
    "import.fields.recipeRetry",
    "import.categories.all",
    "import.categories.frontend_tool",
    "import.categories.local_fullstack",
    "import.categories.ai_web",
    "import.categories.python_gui",
    "import.badges.byok",
    "import.badges.apiKeyRequired",
    "import.badges.staticBuild",
    "import.errors.empty_recipe",
  ] as const;

  it("defines non-empty strings for all recipe keys in both zh-CN and en", () => {
    for (const key of REQUIRED_KEYS) {
      const zhVal = getNestedValue(zhCN as Record<string, unknown>, key);
      const enVal = getNestedValue(en as Record<string, unknown>, key);
      expect(typeof zhVal, `zh-CN:${key}`).toBe("string");
      expect((zhVal as string).trim().length, `zh-CN:${key} non-empty`).toBeGreaterThan(0);
      expect(typeof enVal, `en:${key}`).toBe("string");
      expect((enVal as string).trim().length, `en:${key} non-empty`).toBeGreaterThan(0);
    }
  });
});
