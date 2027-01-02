import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import type { FormEvent, KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  ArchiveIcon,
  CloseIcon,
  CpuIcon,
  FolderIcon,
  GlobeIcon,
  LayersIcon,
  PackageIcon,
  RefreshIcon,
  ShieldKeyIcon,
  SparkIcon,
} from "./Icons";
import { StageOverlay } from "./StageOverlay";
import {
  createAppFromPrompt,
  extractErrorMessage,
  filterRecipesByCategory,
  formatToolchainBytes,
  importSource,
  inspectFictilPackage,
  inspectPortableExe,
  listRecipes,
  listTemplates,
  pickExeFile,
  pickFictilPackageFile,
  validateImportSource,
} from "../lib/fictilApi";
import type {
  AuditRiskLevel,
  BuiltinTemplateInfo,
  CreateFromPromptResult,
  CuratedRecipeInfo,
  FictilPackageInspectReport,
  ImportSourceType,
  ImportValidationError,
  PeMetadata,
  PromptSurfaceHint,
  RecipeCategory,
} from "../lib/fictilApi";

export type ImportModalTab = "prompt" | ImportSourceType;

const TAB_ORDER: readonly ImportModalTab[] = [
  "prompt",
  "recipe",
  "fictil_package",
  "git",
  "local_dir",
  "zip",
  "portable_exe",
  "template",
] as const;

const PROMPT_SURFACE_ORDER: readonly PromptSurfaceHint[] = [
  "auto",
  "desktop_widget",
  "web_window",
] as const;

const PKG_RISK_STYLES: Record<
  AuditRiskLevel,
  { backgroundColor: string; color: string }
> = {
  green: {
    backgroundColor: "var(--fictil-sage-soft)",
    color: "var(--fictil-sage)",
  },
  yellow: {
    backgroundColor: "var(--fictil-amber-soft)",
    color: "var(--fictil-amber)",
  },
  red: {
    backgroundColor: "var(--fictil-danger-soft)",
    color: "var(--fictil-danger)",
  },
};

const SWITCH_ATTRS = { switch: "" } as Record<string, string>;

const RECIPE_CATEGORY_ORDER: readonly (RecipeCategory | "all")[] = [
  "all",
  "frontend_tool",
  "local_fullstack",
  "ai_web",
  "python_gui",
] as const;

interface ImportModalProps {
  open: boolean;
  initialTab?: ImportModalTab;
  onClose: () => void;
  onImported: (jobId: string, appId: string) => void;
  onCreatedFromPrompt?: (result: CreateFromPromptResult) => void;
}

export function ImportModal({
  open,
  initialTab,
  onClose,
  onImported,
  onCreatedFromPrompt,
}: ImportModalProps) {
  const { t, i18n } = useTranslation();
  const isEn = i18n.language === "en";

  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const tabRefs = useRef<Partial<Record<ImportModalTab, HTMLButtonElement | null>>>({});
  const mountedRef = useRef(true);
  const openRef = useRef(open);
  const recipesReqSeqRef = useRef(0);
  const templatesReqSeqRef = useRef(0);

  openRef.current = open;

  const [tab, setTab] = useState<ImportModalTab>("prompt");
  const [recipeCategory, setRecipeCategory] = useState<RecipeCategory | "all">("all");
  const recipeCategoryRef = useRef<RecipeCategory | "all">(recipeCategory);
  recipeCategoryRef.current = recipeCategory;

  const [promptText, setPromptText] = useState("");
  const [promptSurface, setPromptSurface] = useState<PromptSurfaceHint>("auto");
  const [promptEmptyErr, setPromptEmptyErr] = useState(false);

  const [recipeId, setRecipeId] = useState("");
  const [pkgPath, setPkgPath] = useState("");
  const [pkgInspect, setPkgInspect] = useState<FictilPackageInspectReport | null>(
    null,
  );
  const [pkgInspecting, setPkgInspecting] = useState(false);
  const [pkgError, setPkgError] = useState<string | null>(null);
  const pkgReqSeqRef = useRef(0);

  const [gitUrl, setGitUrl] = useState("");
  const [localDir, setLocalDir] = useState("");
  const [zipPath, setZipPath] = useState("");
  const [exePath, setExePath] = useState("");
  const [wrapCliWithWebShell, setWrapCliWithWebShell] = useState(true);
  const [peMeta, setPeMeta] = useState<PeMetadata | null>(null);
  const [peInspecting, setPeInspecting] = useState(false);
  const [peError, setPeError] = useState<string | null>(null);
  const [templateId, setTemplateId] = useState("blank-web-vite");
  const [customName, setCustomName] = useState("");
  const peReqSeqRef = useRef(0);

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
  const promptInputId = useId();
  const promptHintId = useId();
  const promptErrId = useId();
  const pkgInputId = useId();
  const pkgHintId = useId();
  const pkgErrId = useId();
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
  const exeInputId = useId();
  const exeHintId = useId();
  const exeErrId = useId();
  const nameInputId = useId();

  const runPkgInspect = useCallback(async (targetPath: string) => {
    const trimmed = targetPath.trim();
    if (!trimmed || !trimmed.toLowerCase().endsWith(".fictil")) {
      setPkgInspect(null);
      setPkgError(null);
      return;
    }
    const seq = ++pkgReqSeqRef.current;
    setPkgInspecting(true);
    setPkgError(null);
    try {
      const report = await inspectFictilPackage(trimmed);
      if (mountedRef.current && seq === pkgReqSeqRef.current) {
        setPkgInspect(report);
      }
    } catch (err) {
      if (mountedRef.current && seq === pkgReqSeqRef.current) {
        setPkgInspect(null);
        setPkgError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current && seq === pkgReqSeqRef.current) {
        setPkgInspecting(false);
      }
    }
  }, []);

  const handleBrowsePkg = useCallback(async () => {
    try {
      const picked = await pickFictilPackageFile();
      if (picked && mountedRef.current) {
        setPkgPath(picked);
        setFieldError(null);
        setSubmitError(null);
        void runPkgInspect(picked);
      }
    } catch (err) {
      if (mountedRef.current) {
        setPkgError(extractErrorMessage(err));
      }
    }
  }, [runPkgInspect]);

  const runPeInspect = useCallback(async (targetPath: string) => {
    const trimmed = targetPath.trim();
    if (!trimmed || !trimmed.toLowerCase().endsWith(".exe")) {
      setPeMeta(null);
      setPeError(null);
      return;
    }
    const seq = ++peReqSeqRef.current;
    setPeInspecting(true);
    setPeError(null);
    try {
      const meta = await inspectPortableExe(trimmed);
      if (mountedRef.current && seq === peReqSeqRef.current) {
        setPeMeta(meta);
      }
    } catch (err) {
      if (mountedRef.current && seq === peReqSeqRef.current) {
        setPeMeta(null);
        setPeError(extractErrorMessage(err));
      }
    } finally {
      if (mountedRef.current && seq === peReqSeqRef.current) {
        setPeInspecting(false);
      }
    }
  }, []);

  const handleBrowseExe = useCallback(async () => {
    try {
      const picked = await pickExeFile();
      if (picked && mountedRef.current) {
        setExePath(picked);
        setFieldError(null);
        setSubmitError(null);
        void runPeInspect(picked);
      }
    } catch (err) {
      if (mountedRef.current) {
        setPeError(extractErrorMessage(err));
      }
    }
  }, [runPeInspect]);

  useEffect(() => {
    if (!open) return;
    if (initialTab) {
      setTab(initialTab);
    }
    if (bodyRef.current) {
      bodyRef.current.scrollTop = 0;
    }
    setFieldError(null);
    setSubmitError(null);
  }, [open, initialTab]);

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

  function selectTab(next: ImportModalTab) {
    setTab(next);
    setFieldError(null);
    setPromptEmptyErr(false);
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

  function handleTabKeyDown(event: KeyboardEvent<HTMLButtonElement>, current: ImportModalTab) {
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
      case "prompt":
        return promptText;
      case "recipe":
        return recipeId;
      case "fictil_package":
        return pkgPath;
      case "git":
        return gitUrl;
      case "local_dir":
        return localDir;
      case "zip":
        return zipPath;
      case "portable_exe":
        return exePath;
      case "template":
        return templateId;
    }
  }

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
    setSubmitError(null);

    if (tab === "prompt") {
      const trimmedPrompt = promptText.trim();
      if (!trimmedPrompt) {
        setPromptEmptyErr(true);
        return;
      }
      setPromptEmptyErr(false);
      setSubmitting(true);
      try {
        const result = await createAppFromPrompt({
          prompt: trimmedPrompt,
          targetSurface: promptSurface,
          name: customName.trim() || undefined,
        });
        if (!mountedRef.current) return;
        setPromptText("");
        setCustomName("");
        if (!openRef.current) return;
        onClose();
        onCreatedFromPrompt?.(result);
      } catch (err) {
        if (mountedRef.current) {
          setSubmitError(extractErrorMessage(err));
        }
      } finally {
        if (mountedRef.current) {
          setSubmitting(false);
        }
      }
      return;
    }

    const raw = currentRawValue();
    const validationErr = validateImportSource(tab, raw);
    if (validationErr) {
      setFieldError(validationErr);
      return;
    }
    if (tab === "portable_exe" && peMeta?.requiresAdmin) {
      setSubmitError(t("import.portableExe.adminBlocked"));
      return;
    }

    setSubmitting(true);
    try {
      const trimmedName = customName.trim() || undefined;
      const result = await importSource(
        tab === "recipe"
          ? { sourceType: "recipe", recipeId: recipeId.trim(), name: trimmedName }
          : tab === "fictil_package"
            ? { sourceType: "fictil_package", path: pkgPath.trim(), name: trimmedName }
            : tab === "git"
              ? { sourceType: "git", url: gitUrl.trim(), name: trimmedName }
              : tab === "local_dir"
                ? { sourceType: "local_dir", path: localDir.trim(), name: trimmedName }
                : tab === "zip"
                  ? { sourceType: "zip", path: zipPath.trim(), name: trimmedName }
                  : tab === "portable_exe"
                    ? {
                        sourceType: "portable_exe",
                        path: exePath.trim(),
                        wrapCliWithWebShell:
                          peMeta?.subsystem === "console" ? wrapCliWithWebShell : false,
                        name: trimmedName,
                      }
                    : { sourceType: "template", templateId: templateId.trim(), name: trimmedName },
      );
      if (!mountedRef.current) return;
      setGitUrl("");
      setLocalDir("");
      setZipPath("");
      setExePath("");
      setPkgPath("");
      setPkgInspect(null);
      setPkgError(null);
      setPeMeta(null);
      setPeError(null);
      setCustomName("");
      setFieldError(null);
      if (!openRef.current) return;
      onClose();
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

  const tabMeta: Record<ImportModalTab, { icon: typeof GlobeIcon; label: string }> = {
    prompt: { icon: SparkIcon, label: t("import.tabs.prompt") },
    recipe: { icon: LayersIcon, label: t("import.tabs.recipe") },
    fictil_package: { icon: PackageIcon, label: t("import.tabs.fictil_package") },
    git: { icon: GlobeIcon, label: t("import.tabs.git") },
    local_dir: { icon: FolderIcon, label: t("import.tabs.local_dir") },
    zip: { icon: ArchiveIcon, label: t("import.tabs.zip") },
    portable_exe: { icon: CpuIcon, label: t("import.tabs.portable_exe") },
    template: { icon: LayersIcon, label: t("import.tabs.template") },
  };

  return (
    <StageOverlay
      open={open}
      variant="dialog"
      canDismiss={!submitting}
      lightDismiss
      labelledBy={titleId}
      initialFocusRef={titleRef}
      onClose={onClose}
      panelStyle={{ maxWidth: "min(760px, 100%)" }}
    >
      <div
        className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
        style={{ borderColor: "var(--fictil-border)" }}
      >
        <div>
          <h1 ref={titleRef} id={titleId} tabIndex={-1} className="text-lg font-bold tracking-tight">
            {t("import.title")}
          </h1>
          <p className="mt-0.5 text-xs leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("import.subtitle")}
          </p>
        </div>
        <button
          type="button"
          disabled={submitting}
          aria-label={t("common.close")}
          onClick={onClose}
          className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border transition disabled:opacity-60"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface-muted)",
          }}
        >
          <CloseIcon className="h-4 w-4" />
        </button>
      </div>

      <div
        role="tablist"
        aria-label={t("import.tablistLabel")}
        className="flex shrink-0 overflow-x-auto border-b px-3 sm:px-5"
        style={{ borderColor: "var(--fictil-border)" }}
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
              className="fictil-tab inline-flex shrink-0 items-center gap-1.5 px-3.5 py-3 text-xs font-semibold disabled:opacity-60 sm:text-sm"
            >
              <Icon className="h-4 w-4 shrink-0" />
              <span>{tabMeta[item].label}</span>
            </button>
          );
        })}
      </div>

      <form onSubmit={handleSubmit} noValidate className="flex min-h-0 flex-1 flex-col">
        <div ref={bodyRef} className="fictil-scroll min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-5 sm:px-6">
          {submitError && (
            <div
              role="alert"
              className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
              style={{
                backgroundColor: "var(--fictil-danger-soft)",
                borderColor: "var(--fictil-danger)",
                color: "var(--fictil-danger)",
              }}
            >
              <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
              <span>{submitError}</span>
            </div>
          )}

          {/* Tab Panel: One-Sentence Prompt Creator */}
          <div role="tabpanel" aria-labelledby="import-tab-prompt" hidden={tab !== "prompt"} className="space-y-4">
            <div>
              <label htmlFor={promptInputId} className="mb-1 block text-sm font-semibold">
                {t("import.prompt.inputLabel")}
              </label>
              <p
                id={promptHintId}
                className="mb-2 text-xs leading-relaxed"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("import.prompt.hint")}
              </p>
              <textarea
                id={promptInputId}
                rows={3}
                value={promptText}
                placeholder={t("import.prompt.placeholder")}
                aria-invalid={tab === "prompt" && promptEmptyErr ? "true" : "false"}
                aria-describedby={
                  tab === "prompt" && promptEmptyErr
                    ? `${promptHintId} ${promptErrId}`
                    : promptHintId
                }
                onChange={(e) => {
                  setPromptText(e.target.value);
                  if (promptEmptyErr) setPromptEmptyErr(false);
                }}
                className="fictil-input w-full resize-y rounded-xl px-3.5 py-2.5 text-sm leading-relaxed"
              />
              <div className="mt-1.5 min-h-5">
                {tab === "prompt" && promptEmptyErr && (
                  <p
                    id={promptErrId}
                    className="flex items-center gap-1.5 text-xs font-medium"
                    style={{ color: "var(--fictil-danger)" }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t("import.errors.empty_prompt")}</span>
                  </p>
                )}
              </div>
            </div>

            <div className="space-y-1.5">
              <span
                className="block text-xs font-medium"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("import.prompt.examplesLabel")}
              </span>
              <div className="flex flex-wrap gap-1.5">
                {(["pomodoro", "notes", "converter"] as const).map((exKey) => {
                  const text = t(`import.prompt.examples.${exKey}`);
                  return (
                    <button
                      key={exKey}
                      type="button"
                      onClick={() => {
                        setPromptText(text);
                        setPromptEmptyErr(false);
                        if (exKey === "pomodoro" || exKey === "notes") {
                          setPromptSurface("desktop_widget");
                        } else {
                          setPromptSurface("web_window");
                        }
                      }}
                      className="rounded-full border px-3 py-1 text-left text-xs transition hover:opacity-90"
                      style={{
                        borderColor: "var(--fictil-border)",
                        backgroundColor: "var(--fictil-surface-muted)",
                        color: "var(--fictil-ink)",
                      }}
                    >
                      {text}
                    </button>
                  );
                })}
              </div>
            </div>

            <fieldset className="space-y-2 border-0 p-0">
              <legend className="text-xs font-semibold">
                {t("import.prompt.surfaceLabel")}
              </legend>
              <div className="grid gap-2 sm:grid-cols-3">
                {PROMPT_SURFACE_ORDER.map((surface) => {
                  const active = promptSurface === surface;
                  return (
                    <label
                      key={surface}
                      className="flex cursor-pointer flex-col gap-1 rounded-xl border p-3 transition"
                      style={{
                        borderColor: active
                          ? "var(--fictil-accent)"
                          : "var(--fictil-border)",
                        backgroundColor: active
                          ? "var(--fictil-accent-soft)"
                          : "var(--fictil-surface)",
                      }}
                    >
                      <span className="flex items-center gap-2 text-xs font-semibold">
                        <input
                          type="radio"
                          name="promptSurface"
                          value={surface}
                          checked={active}
                          onChange={() => setPromptSurface(surface)}
                          className="fictil-accent-check h-3.5 w-3.5 shrink-0"
                        />
                        <span>{t(`import.prompt.surfaces.${surface}`)}</span>
                      </span>
                      <span
                        className="text-[11px] leading-snug"
                        style={{ color: "var(--fictil-ink-muted)" }}
                      >
                        {t(`import.prompt.surfaces.${surface}Desc`)}
                      </span>
                    </label>
                  );
                })}
              </div>
            </fieldset>
          </div>

          {/* Tab Panel: .fictil Portable Recipe Package */}
          <div role="tabpanel" aria-labelledby="import-tab-fictil_package" hidden={tab !== "fictil_package"} className="space-y-3">
            <div>
              <label htmlFor={pkgInputId} className="mb-1 block text-sm font-medium">
                {t("import.fictilPackage.pathLabel")}
              </label>
              <p
                id={pkgHintId}
                className="mb-2 text-xs leading-relaxed"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("import.fictilPackage.pathHint")}
              </p>
              <div className="flex gap-2">
                <input
                  id={pkgInputId}
                  type="text"
                  value={pkgPath}
                  spellCheck={false}
                  autoComplete="off"
                  autoCorrect="off"
                  autoCapitalize="none"
                  placeholder={t("import.fictilPackage.pathPlaceholder")}
                  aria-invalid={tab === "fictil_package" && fieldError ? "true" : "false"}
                  aria-describedby={
                    tab === "fictil_package" && fieldError
                      ? `${pkgHintId} ${pkgErrId}`
                      : pkgHintId
                  }
                  onChange={(e) => {
                    setPkgPath(e.target.value);
                    if (fieldError) setFieldError(null);
                  }}
                  onBlur={() => {
                    if (pkgPath.trim().length > 0) {
                      const err = validateImportSource("fictil_package", pkgPath);
                      setFieldError(err);
                      if (!err) void runPkgInspect(pkgPath);
                    }
                  }}
                  className="fictil-input font-mono-tech min-w-0 flex-1 rounded-xl px-3.5 py-2.5 text-sm"
                />
                <button
                  type="button"
                  disabled={submitting}
                  onClick={() => void handleBrowsePkg()}
                  className="inline-flex shrink-0 items-center gap-1.5 rounded-xl border px-3.5 py-2 text-xs font-semibold transition disabled:opacity-60"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface)",
                    color: "var(--fictil-ink)",
                  }}
                >
                  <PackageIcon className="h-4 w-4" />
                  <span>{t("import.fictilPackage.browseBtn")}</span>
                </button>
              </div>
              <div className="mt-1.5 min-h-5">
                {tab === "fictil_package" && fieldError && (
                  <p
                    id={pkgErrId}
                    className="flex items-center gap-1.5 text-xs font-medium"
                    style={{ color: "var(--fictil-danger)" }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t(`import.errors.${fieldError}`)}</span>
                  </p>
                )}
              </div>
            </div>

            {pkgInspecting && (
              <div
                className="flex items-center gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface-muted)",
                  color: "var(--fictil-ink-muted)",
                }}
              >
                <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
                <span>{t("import.fictilPackage.inspecting")}</span>
              </div>
            )}

            {pkgError && (
              <div
                role="alert"
                className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
                style={{
                  backgroundColor: "var(--fictil-danger-soft)",
                  borderColor: "var(--fictil-danger)",
                  color: "var(--fictil-danger)",
                }}
              >
                <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                <span>{pkgError}</span>
              </div>
            )}

            {pkgInspect && (
              <div
                className="space-y-2.5 rounded-2xl border p-4"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface-muted)",
                }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <ShieldKeyIcon
                      className="h-4 w-4 shrink-0"
                      style={{ color: "var(--fictil-accent)" }}
                    />
                    <span className="text-xs font-semibold">
                      {t("import.fictilPackage.inspectionTitle")} ·{" "}
                      {pkgInspect.meta.appName}
                    </span>
                  </div>
                  <span
                    className="rounded-full px-2.5 py-0.5 text-[11px] font-semibold"
                    style={PKG_RISK_STYLES[pkgInspect.securityAudit.riskLevel]}
                  >
                    {t(`security.modal.auditRisk.${pkgInspect.securityAudit.riskLevel}`)}
                  </span>
                </div>

                <div className="flex flex-wrap items-center gap-1.5 text-[11px] font-medium">
                  <span
                    className="rounded-full px-2 py-0.5"
                    style={{
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-ink)",
                    }}
                  >
                    {t(`apps.kind.${pkgInspect.meta.kind}`)}
                  </span>
                  <span
                    className="rounded-full px-2 py-0.5"
                    style={{
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-ink-muted)",
                    }}
                  >
                    {t("import.fictilPackage.fileCount", {
                      count: pkgInspect.meta.fileCount,
                    })}
                  </span>
                  {pkgInspect.meta.isWidget && (
                    <span
                      className="rounded-full px-2 py-0.5"
                      style={{
                        backgroundColor: "var(--fictil-accent-soft)",
                        color: "var(--fictil-accent)",
                      }}
                    >
                      {t("import.fictilPackage.widgetBadge")}
                    </span>
                  )}
                  {pkgInspect.meta.hasUpstreamPatch && (
                    <span
                      className="rounded-full px-2 py-0.5"
                      style={{
                        backgroundColor: "var(--fictil-sage-soft)",
                        color: "var(--fictil-sage)",
                      }}
                    >
                      {t("import.fictilPackage.hasPatchBadge")}
                    </span>
                  )}
                </div>

                {pkgInspect.securityAudit.detectedDomains.length > 0 ? (
                  <div className="space-y-1">
                    <span
                      className="block text-[11px] font-semibold"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("import.fictilPackage.domainsTitle")}
                    </span>
                    <div className="flex flex-wrap gap-1">
                      {pkgInspect.securityAudit.detectedDomains.slice(0, 8).map((dom) => (
                        <span
                          key={`${dom.domain}:${dom.sourceFile}`}
                          className="font-mono-tech rounded-md px-1.5 py-0.5 text-[10px]"
                          style={{
                            backgroundColor: "var(--fictil-surface)",
                            color: "var(--fictil-ink)",
                          }}
                          title={`${dom.domain} (${dom.classification}) — ${dom.sourceFile}`}
                        >
                          {dom.domain}
                        </span>
                      ))}
                    </div>
                  </div>
                ) : (
                  <p
                    className="text-xs leading-relaxed"
                    style={{ color: "var(--fictil-sage)" }}
                  >
                    {t("import.fictilPackage.offlineClean")}
                  </p>
                )}
              </div>
            )}
          </div>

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
                style={{ color: "var(--fictil-ink-muted)" }}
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
                        borderColor: active ? "var(--fictil-accent)" : "var(--fictil-border)",
                        backgroundColor: active
                          ? "var(--fictil-accent)"
                          : "var(--fictil-surface-muted)",
                        color: active ? "var(--fictil-accent-ink)" : "var(--fictil-ink-muted)",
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
                    backgroundColor: "var(--fictil-surface-muted)",
                    color: "var(--fictil-ink-muted)",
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
                    backgroundColor: "var(--fictil-danger-soft)",
                    borderColor: "var(--fictil-danger)",
                    color: "var(--fictil-danger)",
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
                      borderColor: "var(--fictil-danger)",
                      backgroundColor: "var(--fictil-surface)",
                      color: "var(--fictil-danger)",
                    }}
                  >
                    <RefreshIcon className="h-3.5 w-3.5" />
                    <span>{t("import.fields.recipeRetry")}</span>
                  </button>
                </div>
              ) : recipes.length === 0 ? (
                <p className="py-2 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
                  {t("import.fields.recipeEmpty")}
                </p>
              ) : filteredRecipes.length === 0 ? (
                <p className="py-2 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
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
                          borderColor: selected ? "var(--fictil-accent)" : "var(--fictil-border)",
                          backgroundColor: selected
                            ? "var(--fictil-accent-soft)"
                            : "var(--fictil-surface)",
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
                                className="fictil-accent-check mt-0.5 h-4 w-4 shrink-0"
                              />
                              <span>{isEn ? recipe.name_en : recipe.name_zh}</span>
                            </span>
                            <span
                              className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                              style={{
                                backgroundColor: selected
                                  ? "var(--fictil-surface)"
                                  : "var(--fictil-surface-muted)",
                                color: "var(--fictil-ink-muted)",
                              }}
                            >
                              {t(`apps.kind.${recipe.kind}`)}
                            </span>
                          </div>
                          <p
                            className="text-xs leading-relaxed"
                            style={{ color: "var(--fictil-ink-muted)" }}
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
                                    ? "var(--fictil-surface)"
                                    : "var(--fictil-surface-muted)",
                                  color: "var(--fictil-ink-muted)",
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
                                borderColor: "var(--fictil-border)",
                                color: "var(--fictil-ink-muted)",
                              }}
                            >
                              {recipe.license}
                            </span>
                            {recipe.supports_static_build && (
                              <span
                                className="rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                                style={{
                                  borderColor: "color-mix(in oklab, var(--fictil-sage) 35%, transparent)",
                                  backgroundColor: "var(--fictil-sage-soft)",
                                  color: "var(--fictil-sage)",
                                }}
                              >
                                {t("import.badges.staticBuild")}
                              </span>
                            )}
                            {recipe.requires_secrets && (
                              <span
                                className="rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                                style={{
                                  borderColor: "color-mix(in oklab, var(--fictil-amber) 35%, transparent)",
                                  backgroundColor: "var(--fictil-amber-soft)",
                                  color: "var(--fictil-amber)",
                                }}
                              >
                                {t("import.badges.apiKeyRequired")}
                              </span>
                            )}
                            {recipe.supports_byok_proxy && (
                              <span
                                className="rounded-full border px-2 py-0.5 text-[10px] font-semibold"
                                style={{
                                  borderColor: "var(--fictil-accent)",
                                  backgroundColor: selected
                                    ? "var(--fictil-surface)"
                                    : "var(--fictil-accent-soft)",
                                  color: "var(--fictil-accent)",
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
                    style={{ color: "var(--fictil-danger)" }}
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
            <p id={gitHintId} className="mb-2 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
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
              className="fictil-input font-mono-tech w-full rounded-xl px-3.5 py-2.5 text-sm"
            />
            <div className="mt-1.5 min-h-5">
              {tab === "git" && fieldError && (
                <p
                  id={gitErrId}
                  className="flex items-center gap-1.5 text-xs font-medium"
                  style={{ color: "var(--fictil-danger)" }}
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
            <p id={dirHintId} className="mb-2 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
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
              className="fictil-input font-mono-tech w-full rounded-xl px-3.5 py-2.5 text-sm"
            />
            <div className="mt-1.5 min-h-5">
              {tab === "local_dir" && fieldError && (
                <p
                  id={dirErrId}
                  className="flex items-center gap-1.5 text-xs font-medium"
                  style={{ color: "var(--fictil-danger)" }}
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
            <p id={zipHintId} className="mb-2 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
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
              className="fictil-input font-mono-tech w-full rounded-xl px-3.5 py-2.5 text-sm"
            />
            <div className="mt-1.5 min-h-5">
              {tab === "zip" && fieldError && (
                <p
                  id={zipErrId}
                  className="flex items-center gap-1.5 text-xs font-medium"
                  style={{ color: "var(--fictil-danger)" }}
                >
                  <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                  <span>{t(`import.errors.${fieldError}`)}</span>
                </p>
              )}
            </div>
          </div>

          {/* Tab Panel: Portable .exe */}
          <div
            role="tabpanel"
            aria-labelledby="import-tab-portable_exe"
            hidden={tab !== "portable_exe"}
            className="space-y-3"
          >
            <div>
              <label htmlFor={exeInputId} className="mb-1.5 block text-sm font-medium">
                {t("import.portableExe.pathLabel")}
              </label>
              <p
                id={exeHintId}
                className="mb-2 text-xs leading-relaxed"
                style={{ color: "var(--fictil-ink-muted)" }}
              >
                {t("import.portableExe.pathHint")}
              </p>
              <div className="flex gap-2">
                <input
                  id={exeInputId}
                  type="text"
                  value={exePath}
                  spellCheck={false}
                  autoComplete="off"
                  autoCorrect="off"
                  autoCapitalize="none"
                  placeholder={t("import.portableExe.pathPlaceholder")}
                  aria-invalid={tab === "portable_exe" && fieldError ? "true" : "false"}
                  aria-describedby={
                    tab === "portable_exe" && fieldError
                      ? `${exeHintId} ${exeErrId}`
                      : exeHintId
                  }
                  onChange={(e) => {
                    setExePath(e.target.value);
                    if (fieldError) setFieldError(null);
                  }}
                  onBlur={() => {
                    if (exePath.trim().length > 0) {
                      const err = validateImportSource("portable_exe", exePath);
                      setFieldError(err);
                      if (!err) void runPeInspect(exePath);
                    }
                  }}
                  className="fictil-input font-mono-tech min-w-0 flex-1 rounded-xl px-3.5 py-2.5 text-sm"
                />
                <button
                  type="button"
                  disabled={submitting}
                  onClick={() => void handleBrowseExe()}
                  className="inline-flex shrink-0 items-center gap-1.5 rounded-xl border px-3.5 py-2 text-xs font-semibold transition disabled:opacity-60"
                  style={{
                    borderColor: "var(--fictil-border-strong)",
                    backgroundColor: "var(--fictil-surface)",
                    color: "var(--fictil-ink)",
                  }}
                >
                  <FolderIcon className="h-4 w-4" />
                  <span>{t("import.portableExe.browseBtn")}</span>
                </button>
              </div>
              <div className="mt-1.5 min-h-5">
                {tab === "portable_exe" && fieldError && (
                  <p
                    id={exeErrId}
                    className="flex items-center gap-1.5 text-xs font-medium"
                    style={{ color: "var(--fictil-danger)" }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t(`import.errors.${fieldError}`)}</span>
                  </p>
                )}
              </div>
            </div>

            {peInspecting && (
              <div
                className="flex items-center gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
                style={{
                  borderColor: "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface-muted)",
                  color: "var(--fictil-ink-muted)",
                }}
              >
                <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />
                <span>{t("import.portableExe.inspecting")}</span>
              </div>
            )}

            {peError && (
              <div
                role="alert"
                className="flex items-start gap-2 rounded-xl border px-3.5 py-2.5 text-xs"
                style={{
                  backgroundColor: "var(--fictil-danger-soft)",
                  borderColor: "var(--fictil-danger)",
                  color: "var(--fictil-danger)",
                }}
              >
                <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                <span>{peError}</span>
              </div>
            )}

            {peMeta && (
              <div
                className="space-y-3 rounded-2xl border p-4"
                style={{
                  borderColor: peMeta.requiresAdmin
                    ? "var(--fictil-danger)"
                    : "var(--fictil-border)",
                  backgroundColor: "var(--fictil-surface-muted)",
                }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <ShieldKeyIcon
                      className="h-4 w-4 shrink-0"
                      style={{
                        color: peMeta.requiresAdmin
                          ? "var(--fictil-danger)"
                          : "var(--fictil-sage)",
                      }}
                    />
                    <span className="text-xs font-semibold">
                      {t("import.portableExe.inspectionTitle")}
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5 text-[11px] font-semibold">
                    <span
                      className="rounded-full px-2 py-0.5"
                      style={{
                        backgroundColor: "var(--fictil-surface)",
                        color: "var(--fictil-ink)",
                      }}
                    >
                      {peMeta.subsystem === "gui"
                        ? t("import.portableExe.subsystemGui")
                        : peMeta.subsystem === "console"
                          ? t("import.portableExe.subsystemConsole")
                          : t("import.portableExe.subsystemUnknown")}
                    </span>
                    <span
                      className="rounded-full px-2 py-0.5"
                      style={{
                        backgroundColor: "var(--fictil-surface)",
                        color: "var(--fictil-ink-muted)",
                      }}
                    >
                      {peMeta.is64bit ? "x64" : "x86"} ·{" "}
                      {formatToolchainBytes(peMeta.fileSizeBytes)}
                    </span>
                    <span
                      className="rounded-full px-2 py-0.5"
                      style={
                        peMeta.signatureStatus === "signed"
                          ? {
                              backgroundColor: "var(--fictil-sage-soft)",
                              color: "var(--fictil-sage)",
                            }
                          : {
                              backgroundColor: "var(--fictil-amber-soft)",
                              color: "var(--fictil-amber)",
                            }
                      }
                    >
                      {peMeta.signatureStatus === "signed"
                        ? t("import.portableExe.signed")
                        : t("import.portableExe.unsigned")}
                    </span>
                  </div>
                </div>

                <p
                  className="font-mono-tech truncate text-[11px]"
                  style={{ color: "var(--fictil-ink-muted)" }}
                  title={peMeta.sha256}
                >
                  SHA-256: {peMeta.sha256}
                </p>

                {peMeta.requiresAdmin ? (
                  <p
                    role="alert"
                    className="flex items-start gap-2 rounded-xl border px-3 py-2 text-xs font-medium"
                    style={{
                      backgroundColor: "var(--fictil-danger-soft)",
                      borderColor: "var(--fictil-danger)",
                      color: "var(--fictil-danger)",
                    }}
                  >
                    <AlertIcon className="mt-0.5 h-4 w-4 shrink-0" />
                    <span>{t("import.portableExe.adminBlocked")}</span>
                  </p>
                ) : (
                  <>
                    <p
                      className="text-xs leading-relaxed"
                      style={{ color: "var(--fictil-ink-muted)" }}
                    >
                      {t("import.portableExe.defaultIsolationNote")}
                    </p>
                    {peMeta.subsystem === "console" && (
                      <label
                        className="flex cursor-pointer items-start justify-between gap-3 rounded-xl border p-3"
                        style={{
                          borderColor: "var(--fictil-border)",
                          backgroundColor: "var(--fictil-surface)",
                        }}
                      >
                        <span className="min-w-0">
                          <span className="block text-xs font-semibold">
                            {t("import.portableExe.wrapCliLabel")}
                          </span>
                          <span
                            className="mt-0.5 block text-[11px] leading-relaxed"
                            style={{ color: "var(--fictil-ink-muted)" }}
                          >
                            {t("import.portableExe.wrapCliHint")}
                          </span>
                        </span>
                        <input
                          type="checkbox"
                          checked={wrapCliWithWebShell}
                          onChange={(e) => setWrapCliWithWebShell(e.target.checked)}
                          className="fictil-switch mt-0.5"
                          {...SWITCH_ATTRS}
                        />
                      </label>
                    )}
                  </>
                )}
              </div>
            )}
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
                    backgroundColor: "var(--fictil-surface-muted)",
                    color: "var(--fictil-ink-muted)",
                  }}
                >
                  <RefreshIcon className="h-4 w-4 animate-spin" />
                  <span>{t("import.fields.templateLoading")}</span>
                </div>
              ) : templates.length === 0 ? (
                <p className="text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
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
                          borderColor: selected ? "var(--fictil-accent)" : "var(--fictil-border)",
                          backgroundColor: selected
                            ? "var(--fictil-accent-soft)"
                            : "var(--fictil-surface)",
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
                              className="fictil-accent-check mt-0.5 h-4 w-4 shrink-0"
                            />
                            <span>{isEn ? tpl.name_en : tpl.name_zh}</span>
                          </span>
                          <div className="flex shrink-0 items-center gap-1">
                            {tpl.is_widget && (
                              <span
                                className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                                style={{
                                  backgroundColor: selected
                                    ? "var(--fictil-surface)"
                                    : "var(--fictil-accent-soft)",
                                  color: "var(--fictil-accent)",
                                }}
                              >
                                {t("import.badges.desktopWidget")}
                              </span>
                            )}
                            <span
                              className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                              style={{
                                backgroundColor: "var(--fictil-surface-muted)",
                                color: "var(--fictil-ink-muted)",
                              }}
                            >
                              {t(`apps.kind.${tpl.kind}`)}
                            </span>
                          </div>
                        </div>
                        <p className="text-xs leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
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
                    style={{ color: "var(--fictil-danger)" }}
                  >
                    <AlertIcon className="h-3.5 w-3.5 shrink-0" />
                    <span>{t(`import.errors.${fieldError}`)}</span>
                  </p>
                )}
              </div>
            </fieldset>
          </div>

          <div className="border-t pt-4" style={{ borderColor: "var(--fictil-border)" }}>
            <label htmlFor={nameInputId} className="mb-1.5 block text-sm font-medium">
              {t("import.fields.customNameLabel")}
            </label>
            <input
              id={nameInputId}
              type="text"
              value={customName}
              placeholder={t("import.fields.customNamePlaceholder")}
              onChange={(e) => setCustomName(e.target.value)}
              className="fictil-input w-full rounded-xl px-3.5 py-2 text-sm"
            />
          </div>
        </div>

        {submitting && (
          <div
            role="status"
            aria-live="polite"
            className="flex shrink-0 items-center gap-2.5 border-t px-5 py-2.5 text-xs sm:px-6"
            style={{
              borderColor: "var(--fictil-border)",
              backgroundColor: "var(--fictil-accent-soft)",
              color: "var(--fictil-ink)",
            }}
          >
            <RefreshIcon
              className="h-4 w-4 shrink-0 animate-spin"
              style={{ color: "var(--fictil-accent)" }}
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
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface-muted)",
          }}
        >
          <button
            type="button"
            disabled={submitting}
            onClick={onClose}
            className="min-h-10 rounded-xl border px-4 py-2 text-sm font-medium transition disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
            }}
          >
            {t("common.cancel")}
          </button>
          <button
            type="submit"
            disabled={submitting || (tab === "portable_exe" && Boolean(peMeta?.requiresAdmin))}
            className="inline-flex min-h-10 items-center gap-2 rounded-xl px-5 py-2 text-sm font-semibold transition disabled:opacity-60"
            style={{
              backgroundColor: "var(--fictil-accent)",
              color: "var(--fictil-accent-ink)",
            }}
          >
            {submitting && <RefreshIcon className="h-4 w-4 animate-spin" />}
            <span>
              {tab === "prompt"
                ? submitting
                  ? t("import.prompt.submitting")
                  : t("import.prompt.submit")
                : submitting
                  ? t(isRemoteImport ? "import.submittingGit" : "import.submitting")
                  : t("import.submit")}
            </span>
          </button>
        </div>
      </form>
    </StageOverlay>
  );
}
