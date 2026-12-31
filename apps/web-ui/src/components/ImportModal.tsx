import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import type { FormEvent, KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  ArchiveIcon,
  CloseIcon,
  FolderIcon,
  GlobeIcon,
  LayersIcon,
  RefreshIcon,
  SparkIcon,
} from "./Icons";
import {
  bindDialogLightDismiss,
  extractErrorMessage,
  filterRecipesByCategory,
  importSource,
  listRecipes,
  listTemplates,
  validateImportSource,
} from "../lib/kilnApi";
import type {
  BuiltinTemplateInfo,
  CuratedRecipeInfo,
  ImportSourceType,
  ImportValidationError,
  RecipeCategory,
} from "../lib/kilnApi";

const TAB_ORDER: readonly ImportSourceType[] = [
  "recipe",
  "git",
  "local_dir",
  "zip",
  "template",
] as const;

const RECIPE_CATEGORY_ORDER: readonly (RecipeCategory | "all")[] = [
  "all",
  "frontend_tool",
  "local_fullstack",
  "ai_web",
  "python_gui",
] as const;

interface ImportModalProps {
  open: boolean;
  initialTab?: ImportSourceType;
  onClose: () => void;
  onImported: (jobId: string, appId: string) => void;
}

export function ImportModal({
  open,
  initialTab,
  onClose,
  onImported,
}: ImportModalProps) {
  const { t, i18n } = useTranslation();
  const isEn = i18n.language === "en";

  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const tabRefs = useRef<Partial<Record<ImportSourceType, HTMLButtonElement | null>>>({});
  const mountedRef = useRef(true);
  const openRef = useRef(open);
  const onCloseRef = useRef(onClose);
  const submittingRef = useRef(false);
  const recipesReqSeqRef = useRef(0);
  const templatesReqSeqRef = useRef(0);

  openRef.current = open;
  onCloseRef.current = onClose;

  const [tab, setTab] = useState<ImportSourceType>("recipe");
  const [recipeCategory, setRecipeCategory] = useState<RecipeCategory | "all">("all");
  const recipeCategoryRef = useRef<RecipeCategory | "all">(recipeCategory);
  recipeCategoryRef.current = recipeCategory;

  const [recipeId, setRecipeId] = useState("");
  const [gitUrl, setGitUrl] = useState("");
  const [localDir, setLocalDir] = useState("");
  const [zipPath, setZipPath] = useState("");
  const [templateId, setTemplateId] = useState("blank-web-vite");
  const [customName, setCustomName] = useState("");

  const [recipes, setRecipes] = useState<CuratedRecipeInfo[]>([]);
  const [recipesLoading, setRecipesLoading] = useState(false);
  const [recipesError, setRecipesError] = useState<string | null>(null);

  const [templates, setTemplates] = useState<BuiltinTemplateInfo[]>([]);
  const [templatesLoading, setTemplatesLoading] = useState(false);

  const [fieldError, setFieldError] = useState<ImportValidationError>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [elapsedSec, setElapsedSec] = useState(0);
  const isRemoteImport = tab === "git" || tab === "recipe";

  const filteredRecipes = useMemo(
    () => filterRecipesByCategory(recipes, recipeCategory),
    [recipes, recipeCategory],
  );

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    submittingRef.current = submitting;
  }, [submitting]);

  useEffect(() => {
    if (!submitting) {
      setElapsedSec(0);
      return;
    }
    setElapsedSec(0);
    const id = window.setInterval(() => {
      setElapsedSec((prev) => prev + 1);
    }, 1000);
    return () => window.clearInterval(id);
  }, [submitting]);

  const titleId = useId();
  const recipeHintId = useId();
  const recipeErrId = useId();
  const gitInputId = useId();
  const gitHintId = useId();
  const gitErrId = useId();
  const dirInputId = useId();
  const dirHintId = useId();
  const dirErrId = useId();
  const zipInputId = useId();
  const zipHintId = useId();
  const zipErrId = useId();
  const nameInputId = useId();

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    if (open) {
      if (initialTab) {
        setTab(initialTab);
      }
      if (!dialog.open) {
        dialog.showModal();
        titleRef.current?.focus({ preventScroll: true });
      }
      if (bodyRef.current) {
        bodyRef.current.scrollTop = 0;
      }
      setFieldError(null);
      setSubmitError(null);
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open, initialTab]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const onDialogClose = () => {
      dialog.returnValue = "";
      if (openRef.current) {
        onCloseRef.current();
      }
    };
    dialog.addEventListener("close", onDialogClose);
    const cleanupLightDismiss = bindDialogLightDismiss(dialog, () => {
      if (!submittingRef.current) {
        dialog.close();
      }
    });
    return () => {
      dialog.removeEventListener("close", onDialogClose);
      cleanupLightDismiss?.();
    };
  }, []);

  const loadRecipes = useCallback(() => {
    const seq = ++recipesReqSeqRef.current;
    setRecipesLoading(true);
    setRecipesError(null);
    void listRecipes()
      .then((list) => {
        if (!mountedRef.current || !openRef.current || seq !== recipesReqSeqRef.current) {
          return;
        }
        setRecipes(list);
        const visible = filterRecipesByCategory(list, recipeCategoryRef.current);
        setRecipeId((prev) => {
          if (prev && visible.some((item) => item.id === prev)) {
            return prev;
          }
          return visible[0]?.id ?? "";
        });
      })
      .catch((err) => {
        if (!mountedRef.current || !openRef.current || seq !== recipesReqSeqRef.current) {
          return;
        }
        setRecipesError(extractErrorMessage(err));
      })
      .finally(() => {
        if (mountedRef.current && seq === recipesReqSeqRef.current) {
          setRecipesLoading(false);
        }
      });
  }, []);

  useEffect(() => {
    if (!open) {
      recipesReqSeqRef.current += 1;
      setRecipesLoading(false);
      return;
    }
    if (recipes.length > 0) return;
    loadRecipes();
    return () => {
      recipesReqSeqRef.current += 1;
    };
  }, [open, recipes.length, loadRecipes]);

  useEffect(() => {
    if (!open) {
      templatesReqSeqRef.current += 1;
      setTemplatesLoading(false);
      return;
    }
    if (templates.length > 0) return;
    const seq = ++templatesReqSeqRef.current;
    setTemplatesLoading(true);
    void listTemplates()
      .then((list) => {
        if (!mountedRef.current || !openRef.current || seq !== templatesReqSeqRef.current) {
          return;
        }
        setTemplates(list);
        setTemplateId((prev) => {
          if (prev && list.some((item) => item.id === prev)) {
            return prev;
          }
          return list[0]?.id ?? "";
        });
      })
      .catch(() => {
        // Leave empty; user can retry opening modal or inspect daemon health.
      })
      .finally(() => {
        if (mountedRef.current && seq === templatesReqSeqRef.current) {
          setTemplatesLoading(false);
        }
      });
    return () => {
      templatesReqSeqRef.current += 1;
    };
  }, [open, templates.length]);

  function selectTab(next: ImportSourceType) {
    setTab(next);
    setFieldError(null);
    setSubmitError(null);
    tabRefs.current[next]?.scrollIntoView?.({
      block: "nearest",
      inline: "nearest",
    });
  }

  function selectCategory(next: RecipeCategory | "all") {
    setRecipeCategory(next);
    const visible = filterRecipesByCategory(recipes, next);
    setRecipeId((prev) => {
      if (prev && visible.some((item) => item.id === prev)) {
        return prev;
      }
      return visible[0]?.id ?? "";
    });
    if (fieldError) setFieldError(null);
  }

  function handleTabKeyDown(event: KeyboardEvent<HTMLButtonElement>, current: ImportSourceType) {
    const idx = TAB_ORDER.indexOf(current);
    let nextIdx = -1;
    if (event.key === "ArrowRight") nextIdx = (idx + 1) % TAB_ORDER.length;
    else if (event.key === "ArrowLeft") nextIdx = (idx - 1 + TAB_ORDER.length) % TAB_ORDER.length;
    else if (event.key === "Home") nextIdx = 0;
    else if (event.key === "End") nextIdx = TAB_ORDER.length - 1;
    if (nextIdx === -1) return;

    event.preventDefault();
    const target = TAB_ORDER[nextIdx];
    selectTab(target);
    tabRefs.current[target]?.focus();
  }

  function currentRawValue(): string {
    switch (tab) {
      case "recipe":
        return recipeId;
      case "git":
        return gitUrl;
      case "local_dir":
        return localDir;
      case "zip":
        return zipPath;
      case "template":
        return templateId;
    }
  }

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
    setSubmitError(null);

    const raw = currentRawValue();
    const validationErr = validateImportSource(tab, raw);
    if (validationErr) {
      setFieldError(validationErr);
      return;
    }

    setSubmitting(true);
    try {
      const trimmedName = customName.trim() || undefined;
      const result = await importSource(
        tab === "recipe"
          ? { sourceType: "recipe", recipeId: recipeId.trim(), name: trimmedName }
          : tab === "git"
            ? { sourceType: "git", url: gitUrl.trim(), name: trimmedName }
            : tab === "local_dir"
              ? { sourceType: "local_dir", path: localDir.trim(), name: trimmedName }
              : tab === "zip"
                ? { sourceType: "zip", path: zipPath.trim(), name: trimmedName }
                : { sourceType: "template", templateId: templateId.trim(), name: trimmedName },
      );
      if (!mountedRef.current) return;
      setGitUrl("");
      setLocalDir("");
      setZipPath("");
      setCustomName("");
      setFieldError(null);
      if (!openRef.current) return;
      dialogRef.current?.close();
      onImported(result.job_id, result.app_id);
    } catch (err) {
      if (mountedRef.current) {
        setSubmitError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current) {
        setSubmitting(false);
      }
    }
  }

  const tabMeta: Record<ImportSourceType, { icon: typeof GlobeIcon; label: string }> = {
    recipe: { icon: SparkIcon, label: t("import.tabs.recipe") },
    git: { icon: GlobeIcon, label: t("import.tabs.git") },
    local_dir: { icon: FolderIcon, label: t("import.tabs.local_dir") },
    zip: { icon: ArchiveIcon, label: t("import.tabs.zip") },
    template: { icon: LayersIcon, label: t("import.tabs.template") },
  };

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby={titleId}
      className="kiln-dialog max-w-[min(760px,calc(100vw-2rem))]"
      onCancel={(e) => {
        if (submitting) {
          e.preventDefault();
        }
      }}
      {...({ closedby: submitting ? "none" : "any" } as Record<string, string>)}
    >
      <div
        className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
        style={{ borderColor: "var(--kiln-border)" }}
      >
        <div>
          <h1 ref={titleRef} id={titleId} tabIndex={-1} className="text-lg font-bold tracking-tight">
            {t("import.title")}
          </h1>
          <p className="mt-0.5 text-xs leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
            {t("import.subtitle")}
          </p>
        </div>
        <button
          type="button"
          disabled={submitting}
          aria-label={t("common.close")}
          onClick={() => dialogRef.current?.close()}
          className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition disabled:opacity-60"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface-muted)",
          }}
        >
          <CloseIcon className="h-4 w-4" />
        </button>
      </div>

      <div
        role="tablist"
        aria-label={t("import.tablistLabel")}
        className="flex shrink-0 overflow-x-auto border-b px-3 sm:px-5"
        style={{ borderColor: "var(--kiln-border)" }}
      >
        {TAB_ORDER.map((item) => {
          const active = tab === item;
          const Icon = tabMeta[item].icon;
          return (
            <button
              key={item}
              ref={(el) => {
                tabRefs.current[item] = el;
              }}
              id={`import-tab-${item}`}
              type="button"
              role="tab"
              disabled={submitting}
              aria-selected={active}
              tabIndex={active ? 0 : -1}
              onClick={() => selectTab(item)}
              onKeyDown={(e) => handleTabKeyDown(e, item)}
              className="kiln-tab inline-flex shrink-0 items-center gap-1.5 px-3.5 py-3 text-xs font-semibold disabled:opacity-60 sm:text-sm"
            >
              <Icon className="h-4 w-4 shrink-0" />
              <span>{tabMeta[item].label}</span>
            </button>
          );
        })}
      </div>

      <form onSubmit={handleSubmit} noValidate className="flex min-h-0 flex-1 flex-col">
        <div ref={bodyRef} className="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-5 sm:px-6">
          {submitError && (
            <div
              role="alert"
              className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
              style={{
                backgroundColor: "var(--kiln-danger-soft)",
                borderColor: "var(--kiln-danger)",
                color: "var(--kiln-danger)",
              }}
            >
              <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
              <span>{submitError}</span>
            </div>
          )}

          {/* Tab Panel: Curated Recipes */}
          <div role="tabpanel" aria-labelledby="import-tab-recipe" hidden={tab !== "recipe"}>
            <fieldset
              className="space-y-3 border-0 p-0"
              aria-describedby={
                tab === "recipe" && fieldError ? `${recipeHintId} ${recipeErrId}` : recipeHintId
              }
            >
              <legend className="mb-1 text-sm font-medium">
                {t("import.fields.recipeLabel")}
              </legend>
              <p
                id={recipeHintId}
                className="text-xs leading-relaxed"
                style={{ color: "var(--kiln-ink-muted)" }}
              >
                {t("import.fields.recipeHint")}
              </p>

              <div
                role="group"
                aria-label={t("import.fields.recipeCategoryLabel")}
                className="flex flex-wrap gap-1.5"
              >
                {RECIPE_CATEGORY_ORDER.map((cat) => {
                  const active = recipeCategory === cat;
                  return (
                    <button
                      key={cat}
                      type="button"
                      aria-pressed={active}
                      onClick={() => selectCategory(cat)}
                      className="rounded-full border px-3 py-1 text-xs font-medium transition"
                      style={{
                        borderColor: active ? "var(--kiln-accent)" : "var(--kiln-border)",
                        backgroundColor: active
                          ? "var(--kiln-accent)"
                          : "var(--kiln-surface-muted)",
                        color: active ? "var(--kiln-accent-ink)" : "var(--kiln-ink-muted)",
                      }}
                    >
                      {t(`import.categories.${cat}`)}
                    </button>
                  );
                })}
              </div>

              {recipesLoading ? (
                <div
                  className="flex items-center gap-2 rounded-xl px-3.5 py-5 text-xs"
                  style={{
                    backgroundColor: "var(--kiln-surface-muted)",
                    color: "var(--kiln-ink-muted)",
                  }}
                >
                  <RefreshIcon className="h-4 w-4 animate-spin" />
                  <span>{t("import.fields.recipeLoading")}</span>
                </div>
              ) : recipesError ? (
                <div
                  role="alert"
                  className="flex flex-wrap items-center justify-between gap-3 rounded-xl border px-3.5 py-3 text-xs"
                  style={{
                    backgroundColor: "var(--kiln-danger-soft)",
                    borderColor: "var(--kiln-danger)",
                    color: "var(--kiln-danger)",
                  }}
                >
                  <div className="flex items-start gap-2">
                    <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                    <span>{t("import.fields.recipeLoadError")}</span>
                  </div>
                  <button
                    type="button"
                    onClick={loadRecipes}
                    className="inline-flex shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1 text-xs font-semibold transition"
                    style={{
                      borderColor: "var(--kiln-danger)",
                      backgroundColor: "var(--kiln-surface)",
                      color: "var(--kiln-danger)",
                    }}
                  >
                    <RefreshIcon className="h-3.5 w-3.5" />
                    <span>{t("import.fields.recipeRetry")}</span>
                  </button>
                </div>
              ) : recipes.length === 0 ? (
                <p className="py-2 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("import.fields.recipeEmpty")}
                </p>
              ) : filteredRecipes.length === 0 ? (
                <p className="py-2 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("import.fields.recipeEmptyCategory")}
                </p>
              ) : (
                <div className="grid gap-2.5 sm:grid-cols-2">
                  {filteredRecipes.map((recipe) => {
                    const selected = recipeId === recipe.id;
                    return (
                      <label
                        key={recipe.id}
                        className="flex cursor-pointer flex-col justify-between gap-2.5 rounded-xl border p-3.5 transition"
                        style={{
                          borderColor: selected ? "var(--kiln-accent)" : "var(--kiln-border)",
                          backgroundColor: selected
                            ? "var(--kiln-accent-soft)"
                            : "var(--kiln-surface)",
                        }}
                      >
                        <div className="space-y-1.5">
                          <div className="flex items-start justify-between gap-2">
                            <span className="flex items-start gap-2 text-sm font-semibold leading-snug">
                              <input
                                type="radio"
                                name="recipeId"
                                value={recipe.id}
                                checked={selected}
                                onChange={() => {
                                  setRecipeId(recipe.id);
                                  if (fieldError) setFieldError(null);
                                }}
                                className="kiln-accent-check mt-0.5 h-4 w-4 shrink-0"
                              />
                              <span>{isEn ? recipe.name_en : recipe.name_zh}</span>
                            </span>
                            <span
                              className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                              style={{
                                backgroundColor: selected
                                  ? "var(--kiln-surface)"
                                  : "var(--kiln-surface-muted)",
                                color: "var(--kiln-ink-muted)",
                              }}
                            >
                              {t(`apps.kind.${recipe.kind}`)}
                            </span>
                          </div>
                          <p
                            className="text-xs leading-relaxed"
                            style={{ color: "var(--kiln-ink-muted)" }}
                          >
                            {isEn ? recipe.description_en : recipe.description_zh}
                          </p>
                        </div>

                        <div className="space-y-1.5">
                          <div className="flex flex-wrap gap-1">
                            {recipe.stack.map((tech) => (
                              <span
                                key={tech}
                                className="font-mono-tech rounded-md px-1.5 py-0.5 text-[10px] font-medium"
                                style={{
                                  backgroundColor: selected
                                    ? "var(--kiln-surface)"
                                    : "var(--kiln-surface-muted)",
                                  color: "var(--kiln-ink-muted)",
                                }}
                              >
                                {tech}
                              </span>
                            ))}
                          </div>
                          <div className="flex flex-wrap items-center gap-1.5">
                            <span
                              className="font-mono-tech rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                              style={{
                                borderColor: "var(--kiln-border)",
                                color: "var(--kiln-ink-muted)",
                              }}
                            >
                              {recipe.license}
                            </span>
                            {recipe.supports_static_build && (
                              <span
                                className="rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                                style={{
                                  borderColor: "color-mix(in oklab, var(--kiln-sage) 35%, transparent)",
                                  backgroundColor: "var(--kiln-sage-soft)",
                                  color: "var(--kiln-sage)",
                                }}
                              >
                                {t("import.badges.staticBuild")}
                              </span>
                            )}
                            {recipe.requires_secrets && (
                              <span
                                className="rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                                style={{
                                  borderColor: "color-mix(in oklab, var(--kiln-amber) 35%, transparent)",
                                  backgroundColor: "var(--kiln-amber-soft)",
                                  color: "var(--kiln-amber)",
                                }}
                              >
                                {t("import.badges.apiKeyRequired")}
                              </span>
                            )}
                            {recipe.supports_byok_proxy && (
                              <span
                                className="rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                                style={{
                                  borderColor: "var(--kiln-accent)",
                                  backgroundColor: selected
                                    ? "var(--kiln-surface)"
                                    : "var(--kiln-accent-soft)",
                                  color: "var(--kiln-accent)",
                                }}
                              >
                                {t("import.badges.byok")}
                              </span>
                            )}
                          </div>
                        </div>
                      </label>
                    );
                  })}
                </div>
              )}

              <div className="min-h-5">
                {tab === "recipe" && fieldError && (
                  <p
                    id={recipeErrId}
                    className="flex items-center gap-1.5 text-xs font-medium"
                    style={{ color: "var(--kiln-danger)" }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t(`import.errors.${fieldError}`)}</span>
                  </p>
                )}
              </div>
            </fieldset>
          </div>

          {/* Tab Panel: Git */}
          <div role="tabpanel" aria-labelledby="import-tab-git" hidden={tab !== "git"}>
            <label htmlFor={gitInputId} className="mb-1.5 block text-sm font-medium">
              {t("import.fields.gitUrlLabel")}
            </label>
            <p id={gitHintId} className="mb-2 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("import.fields.gitUrlHint")}
            </p>
            <input
              id={gitInputId}
              type="url"
              value={gitUrl}
              spellCheck={false}
              autoComplete="off"
              autoCorrect="off"
              autoCapitalize="none"
              placeholder={t("import.fields.gitUrlPlaceholder")}
              aria-invalid={tab === "git" && fieldError ? "true" : "false"}
              aria-describedby={tab === "git" && fieldError ? `${gitHintId} ${gitErrId}` : gitHintId}
              onChange={(e) => {
                setGitUrl(e.target.value);
                if (fieldError) setFieldError(null);
              }}
              onBlur={() => {
                if (gitUrl.trim().length > 0) {
                  setFieldError(validateImportSource("git", gitUrl));
                }
              }}
              className="kiln-input font-mono-tech w-full rounded-xl px-3.5 py-2.5 text-sm"
            />
            <div className="mt-1.5 min-h-5">
              {tab === "git" && fieldError && (
                <p
                  id={gitErrId}
                  className="flex items-center gap-1.5 text-xs font-medium"
                  style={{ color: "var(--kiln-danger)" }}
                >
                  <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>{t(`import.errors.${fieldError}`)}</span>
                </p>
              )}
            </div>
          </div>

          {/* Tab Panel: Local Folder */}
          <div role="tabpanel" aria-labelledby="import-tab-local_dir" hidden={tab !== "local_dir"}>
            <label htmlFor={dirInputId} className="mb-1.5 block text-sm font-medium">
              {t("import.fields.localDirLabel")}
            </label>
            <p id={dirHintId} className="mb-2 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("import.fields.localDirHint")}
            </p>
            <input
              id={dirInputId}
              type="text"
              value={localDir}
              spellCheck={false}
              autoComplete="off"
              autoCorrect="off"
              autoCapitalize="none"
              placeholder={t("import.fields.localDirPlaceholder")}
              aria-invalid={tab === "local_dir" && fieldError ? "true" : "false"}
              aria-describedby={
                tab === "local_dir" && fieldError ? `${dirHintId} ${dirErrId}` : dirHintId
              }
              onChange={(e) => {
                setLocalDir(e.target.value);
                if (fieldError) setFieldError(null);
              }}
              onBlur={() => {
                if (localDir.trim().length > 0) {
                  setFieldError(validateImportSource("local_dir", localDir));
                }
              }}
              className="kiln-input font-mono-tech w-full rounded-xl px-3.5 py-2.5 text-sm"
            />
            <div className="mt-1.5 min-h-5">
              {tab === "local_dir" && fieldError && (
                <p
                  id={dirErrId}
                  className="flex items-center gap-1.5 text-xs font-medium"
                  style={{ color: "var(--kiln-danger)" }}
                >
                  <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>{t(`import.errors.${fieldError}`)}</span>
                </p>
              )}
            </div>
          </div>

          {/* Tab Panel: ZIP Archive */}
          <div role="tabpanel" aria-labelledby="import-tab-zip" hidden={tab !== "zip"}>
            <label htmlFor={zipInputId} className="mb-1.5 block text-sm font-medium">
              {t("import.fields.zipPathLabel")}
            </label>
            <p id={zipHintId} className="mb-2 text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
              {t("import.fields.zipPathHint")}
            </p>
            <input
              id={zipInputId}
              type="text"
              value={zipPath}
              spellCheck={false}
              autoComplete="off"
              autoCorrect="off"
              autoCapitalize="none"
              placeholder={t("import.fields.zipPathPlaceholder")}
              aria-invalid={tab === "zip" && fieldError ? "true" : "false"}
              aria-describedby={tab === "zip" && fieldError ? `${zipHintId} ${zipErrId}` : zipHintId}
              onChange={(e) => {
                setZipPath(e.target.value);
                if (fieldError) setFieldError(null);
              }}
              onBlur={() => {
                if (zipPath.trim().length > 0) {
                  setFieldError(validateImportSource("zip", zipPath));
                }
              }}
              className="kiln-input font-mono-tech w-full rounded-xl px-3.5 py-2.5 text-sm"
            />
            <div className="mt-1.5 min-h-5">
              {tab === "zip" && fieldError && (
                <p
                  id={zipErrId}
                  className="flex items-center gap-1.5 text-xs font-medium"
                  style={{ color: "var(--kiln-danger)" }}
                >
                  <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>{t(`import.errors.${fieldError}`)}</span>
                </p>
              )}
            </div>
          </div>

          {/* Tab Panel: Blank Templates */}
          <div role="tabpanel" aria-labelledby="import-tab-template" hidden={tab !== "template"}>
            <fieldset className="space-y-2.5 border-0 p-0">
              <legend className="mb-2 text-sm font-medium">
                {t("import.fields.templateLabel")}
              </legend>
              {templatesLoading ? (
                <div
                  className="flex items-center gap-2 rounded-xl px-3.5 py-4 text-xs"
                  style={{
                    backgroundColor: "var(--kiln-surface-muted)",
                    color: "var(--kiln-ink-muted)",
                  }}
                >
                  <RefreshIcon className="h-4 w-4 animate-spin" />
                  <span>{t("import.fields.templateLoading")}</span>
                </div>
              ) : templates.length === 0 ? (
                <p className="text-xs" style={{ color: "var(--kiln-ink-muted)" }}>
                  {t("import.fields.templateEmpty")}
                </p>
              ) : (
                <div className="grid gap-2.5 sm:grid-cols-2">
                  {templates.map((tpl) => {
                    const selected = templateId === tpl.id;
                    return (
                      <label
                        key={tpl.id}
                        className="flex cursor-pointer flex-col justify-between gap-2 rounded-xl border p-3.5 transition"
                        style={{
                          borderColor: selected ? "var(--kiln-accent)" : "var(--kiln-border)",
                          backgroundColor: selected
                            ? "var(--kiln-accent-soft)"
                            : "var(--kiln-surface)",
                        }}
                      >
                        <div className="flex items-start justify-between gap-2">
                          <span className="flex items-start gap-2 text-sm font-semibold">
                            <input
                              type="radio"
                              name="templateId"
                              value={tpl.id}
                              checked={selected}
                              onChange={() => {
                                setTemplateId(tpl.id);
                                if (fieldError) setFieldError(null);
                              }}
                              className="kiln-accent-check mt-0.5 h-4 w-4 shrink-0"
                            />
                            <span>{isEn ? tpl.name_en : tpl.name_zh}</span>
                          </span>
                          <span
                            className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                            style={{
                              backgroundColor: "var(--kiln-surface-muted)",
                              color: "var(--kiln-ink-muted)",
                            }}
                          >
                            {t(`apps.kind.${tpl.kind}`)}
                          </span>
                        </div>
                        <p className="text-xs leading-relaxed" style={{ color: "var(--kiln-ink-muted)" }}>
                          {isEn ? tpl.description_en : tpl.description_zh}
                        </p>
                      </label>
                    );
                  })}
                </div>
              )}
              <div className="min-h-5">
                {tab === "template" && fieldError && (
                  <p
                    className="flex items-center gap-1.5 text-xs font-medium"
                    style={{ color: "var(--kiln-danger)" }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t(`import.errors.${fieldError}`)}</span>
                  </p>
                )}
              </div>
            </fieldset>
          </div>

          <div className="border-t pt-4" style={{ borderColor: "var(--kiln-border)" }}>
            <label htmlFor={nameInputId} className="mb-1.5 block text-sm font-medium">
              {t("import.fields.customNameLabel")}
            </label>
            <input
              id={nameInputId}
              type="text"
              value={customName}
              placeholder={t("import.fields.customNamePlaceholder")}
              onChange={(e) => setCustomName(e.target.value)}
              className="kiln-input w-full rounded-xl px-3.5 py-2 text-sm"
            />
          </div>
        </div>

        {submitting && (
          <div
            role="status"
            aria-live="polite"
            className="flex shrink-0 items-center gap-2.5 border-t px-5 py-2.5 text-xs sm:px-6"
            style={{
              borderColor: "var(--kiln-border)",
              backgroundColor: "var(--kiln-accent-soft)",
              color: "var(--kiln-ink)",
            }}
          >
            <RefreshIcon
              className="h-4 w-4 shrink-0 animate-spin"
              style={{ color: "var(--kiln-accent)" }}
            />
            <span className="leading-relaxed">
              {t(isRemoteImport ? "import.submittingGitStatus" : "import.submittingLocalStatus", {
                seconds: elapsedSec,
              })}
            </span>
          </div>
        )}

        <div
          className="flex shrink-0 items-center justify-end gap-2.5 border-t px-5 py-3.5 sm:px-6"
          style={{
            borderColor: "var(--kiln-border)",
            backgroundColor: "var(--kiln-surface-muted)",
          }}
        >
          <button
            type="button"
            disabled={submitting}
            onClick={() => dialogRef.current?.close()}
            className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
            style={{
              borderColor: "var(--kiln-border-strong)",
              backgroundColor: "var(--kiln-surface)",
            }}
          >
            {t("common.cancel")}
          </button>
          <button
            type="submit"
            disabled={submitting}
            className="inline-flex min-h-10 items-center gap-2 rounded-xl px-5 py-2 text-sm font-semibold transition disabled:opacity-60"
            style={{
              backgroundColor: "var(--kiln-accent)",
              color: "var(--kiln-accent-ink)",
            }}
          >
            {submitting && <RefreshIcon className="h-4 w-4 animate-spin" />}
            <span>
              {submitting
                ? t(isRemoteImport ? "import.submittingGit" : "import.submitting")
                : t("import.submit")}
            </span>
          </button>
        </div>
      </form>
    </dialog>
  );
}
