import { useId, useMemo } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CheckIcon,
  PlusIcon,
  RefreshIcon,
} from "./Icons";
import {
  filterRecipesByCategoryAndQuery,
  matchRecipeToLibrary,
} from "../lib/homeView";
import type {
  AppRecord,
  CuratedRecipeInfo,
  RecipeCategory,
} from "../lib/fictilApi";

const CATEGORY_ORDER: readonly (RecipeCategory | "all")[] = [
  "all",
  "frontend_tool",
  "local_fullstack",
  "ai_web",
  "python_gui",
] as const;

export interface CuratedGalleryProps {
  recipes: readonly CuratedRecipeInfo[];
  loading: boolean;
  error: string | null;
  category: RecipeCategory | "all";
  query: string;
  installingRecipeId: string | null;
  apps: readonly AppRecord[];
  activeJobsByApp: Readonly<Record<string, string>>;
  onCategoryChange: (next: RecipeCategory | "all") => void;
  onRetryLoad: () => void;
  onInstallRecipe: (recipe: CuratedRecipeInfo) => void;
  onFocusLibraryApp: (app: AppRecord) => void;
  onOpenProgress: (jobId: string, appId: string) => void;
  onRetryOnboarding: (appId: string) => void;
}

export function CuratedGallery({
  recipes,
  loading,
  error,
  category,
  query,
  installingRecipeId,
  apps,
  activeJobsByApp,
  onCategoryChange,
  onRetryLoad,
  onInstallRecipe,
  onFocusLibraryApp,
  onOpenProgress,
  onRetryOnboarding,
}: CuratedGalleryProps) {
  const { t, i18n } = useTranslation();
  const headingId = useId();
  const isEn = i18n.language.toLowerCase().startsWith("en");

  const filteredRecipes = useMemo(
    () => filterRecipesByCategoryAndQuery(recipes, category, query),
    [recipes, category, query],
  );

  return (
    <section
      id="curated-gallery"
      aria-labelledby={headingId}
      className="space-y-4 border-t pt-7"
      style={{ borderColor: "var(--fictil-border)" }}
    >
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 id={headingId} className="text-lg font-semibold tracking-tight">
            {t("home.gallery.title")}
          </h2>
          <p
            className="mt-0.5 text-sm"
            style={{ color: "var(--fictil-ink-muted)" }}
          >
            {t("home.gallery.subtitle")}
          </p>
        </div>

        <div
          role="group"
          aria-label={t("import.fields.recipeCategoryLabel")}
          className="flex flex-wrap items-center gap-1.5"
        >
          {CATEGORY_ORDER.map((item) => {
            const active = category === item;
            return (
              <button
                key={item}
                type="button"
                aria-pressed={active}
                onClick={() => onCategoryChange(item)}
                className="rounded-full px-3 py-1 text-xs font-semibold transition"
                style={
                  active
                    ? {
                        backgroundColor: "var(--fictil-accent)",
                        color: "var(--fictil-accent-ink)",
                      }
                    : {
                        backgroundColor: "var(--fictil-surface-muted)",
                        color: "var(--fictil-ink-muted)",
                      }
                }
              >
                {t(`import.categories.${item}`)}
              </button>
            );
          })}
        </div>
      </div>

      {loading ? (
        <div
          className="fictil-surface-elevated flex items-center justify-center gap-2.5 rounded-2xl p-8 text-sm"
          style={{ color: "var(--fictil-ink-muted)" }}
        >
          <RefreshIcon
            className="h-4 w-4 motion-safe:animate-spin"
            style={{ color: "var(--fictil-accent)" }}
          />
          <span>{t("import.fields.recipeLoading")}</span>
        </div>
      ) : error ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-3 rounded-2xl border px-4 py-3.5 text-sm"
          style={{
            backgroundColor: "var(--fictil-danger-soft)",
            borderColor:
              "color-mix(in oklab, var(--fictil-danger) 42%, transparent)",
            color: "var(--fictil-danger)",
          }}
        >
          <div className="flex min-w-0 items-start gap-2">
            <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
            <div className="min-w-0">
              <p className="font-medium">{t("import.fields.recipeLoadError")}</p>
              <p className="mt-0.5 break-words text-xs opacity-85">{error}</p>
            </div>
          </div>

          <button
            type="button"
            onClick={onRetryLoad}
            className="fictil-glass-btn inline-flex h-8 shrink-0 items-center gap-1.5 rounded-xl px-3 text-xs font-semibold"
            style={{ color: "var(--fictil-ink)" }}
          >
            <RefreshIcon className="h-3.5 w-3.5" />
            <span>{t("import.fields.recipeRetry")}</span>
          </button>
        </div>
      ) : filteredRecipes.length === 0 ? (
        <div
          className="fictil-surface-elevated rounded-2xl px-6 py-8 text-center text-sm"
          style={{ color: "var(--fictil-ink-muted)" }}
        >
          {t("home.gallery.emptyMatch")}
        </div>
      ) : (
        <div className="grid gap-3.5 sm:grid-cols-2 lg:grid-cols-3">
          {filteredRecipes.map((recipe) => {
            const match = matchRecipeToLibrary(recipe, apps, activeJobsByApp);
            const isThisInstalling = installingRecipeId === recipe.id;
            const anyInstalling = installingRecipeId !== null;
            const displayName = isEn ? recipe.name_en : recipe.name_zh;
            const displayDesc = isEn
              ? recipe.description_en
              : recipe.description_zh;

            return (
              <article
                key={recipe.id}
                className="fictil-surface-elevated flex flex-col justify-between gap-3.5 rounded-2xl p-4"
              >
                <div className="space-y-2.5">
                  <div className="space-y-1.5">
                    <h3
                      className="truncate text-sm font-bold tracking-tight"
                      title={displayName}
                    >
                      {displayName}
                    </h3>

                    <div className="flex flex-wrap items-center gap-1.5">
                      <span
                        className="rounded-full px-2 py-0.5 text-[11px] font-medium"
                        style={{
                          backgroundColor: "var(--fictil-surface-muted)",
                          color: "var(--fictil-ink-muted)",
                        }}
                      >
                        {t(`apps.kind.${recipe.kind}`)}
                      </span>
                      <span
                        className="font-mono-tech rounded-full px-2 py-0.5 text-[11px] font-medium"
                        style={{
                          backgroundColor: "var(--fictil-surface-muted)",
                          color: "var(--fictil-ink-muted)",
                        }}
                      >
                        {recipe.license}
                      </span>
                    </div>
                  </div>

                  <p
                    className="line-clamp-2 text-xs leading-relaxed"
                    style={{ color: "var(--fictil-ink-muted)" }}
                    title={displayDesc}
                  >
                    {displayDesc}
                  </p>

                  {(recipe.supports_static_build ||
                    recipe.supports_byok_proxy ||
                    recipe.requires_secrets) && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      {recipe.supports_static_build && (
                        <span
                          className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                          style={{
                            backgroundColor: "var(--fictil-sage-soft)",
                            color: "var(--fictil-sage)",
                          }}
                        >
                          {t("import.badges.staticBuild")}
                        </span>
                      )}
                      {recipe.supports_byok_proxy && (
                        <span
                          className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                          style={{
                            backgroundColor: "var(--fictil-accent-soft)",
                            color: "var(--fictil-accent)",
                          }}
                        >
                          {t("import.badges.byok")}
                        </span>
                      )}
                      {recipe.requires_secrets && (
                        <span
                          className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                          style={{
                            backgroundColor: "var(--fictil-amber-soft)",
                            color: "var(--fictil-amber)",
                          }}
                        >
                          {t("import.badges.apiKeyRequired")}
                        </span>
                      )}
                    </div>
                  )}
                </div>

                <div>
                  {match.status === "in_library" ? (
                    <button
                      type="button"
                      onClick={() => onFocusLibraryApp(match.app)}
                      className="inline-flex h-9 w-full items-center justify-center gap-1.5 rounded-xl border px-3 text-xs font-semibold transition"
                      style={{
                        backgroundColor: "var(--fictil-sage-soft)",
                        borderColor:
                          "color-mix(in oklab, var(--fictil-sage) 34%, transparent)",
                        color: "var(--fictil-sage)",
                      }}
                    >
                      <CheckIcon className="h-3.5 w-3.5 shrink-0" />
                      <span>{t("home.gallery.inLibrary")}</span>
                    </button>
                  ) : match.status === "assembling" ? (
                    <button
                      type="button"
                      onClick={() => onOpenProgress(match.jobId, match.app.id)}
                      className="inline-flex h-9 w-full items-center justify-center gap-1.5 rounded-xl border px-3 text-xs font-semibold transition"
                      style={{
                        backgroundColor: "var(--fictil-amber-soft)",
                        borderColor:
                          "color-mix(in oklab, var(--fictil-amber) 36%, transparent)",
                        color: "var(--fictil-amber)",
                      }}
                    >
                      <RefreshIcon className="h-3.5 w-3.5 shrink-0 motion-safe:animate-spin" />
                      <span>{t("home.gallery.assembling")}</span>
                    </button>
                  ) : match.status === "incomplete" ? (
                    <button
                      type="button"
                      onClick={() => onRetryOnboarding(match.app.id)}
                      className="fictil-glass-btn-accent inline-flex h-9 w-full items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-semibold"
                    >
                      <RefreshIcon className="h-3.5 w-3.5 shrink-0" />
                      <span>{t("home.gallery.resumeSetup")}</span>
                    </button>
                  ) : (
                    <button
                      type="button"
                      disabled={anyInstalling}
                      onClick={() => onInstallRecipe(recipe)}
                      className="fictil-glass-btn inline-flex h-9 w-full items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-semibold disabled:cursor-not-allowed disabled:opacity-55"
                    >
                      {isThisInstalling ? (
                        <>
                          <RefreshIcon className="h-3.5 w-3.5 shrink-0 motion-safe:animate-spin" />
                          <span>{t("home.gallery.installing")}</span>
                        </>
                      ) : (
                        <>
                          <PlusIcon className="h-3.5 w-3.5 shrink-0" />
                          <span>{t("home.gallery.oneClickInstall")}</span>
                        </>
                      )}
                    </button>
                  )}
                </div>
              </article>
            );
          })}
        </div>
      )}
    </section>
  );
}
