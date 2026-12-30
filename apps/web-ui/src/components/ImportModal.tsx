import { useEffect, useId, useRef, useState } from "react";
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
} from "./Icons";
import {
  bindDialogLightDismiss,
  extractErrorMessage,
  importSource,
  listTemplates,
  validateImportSource,
} from "../lib/kilnApi";
import type {
  BuiltinTemplateInfo,
  ImportSourceType,
  ImportValidationError,
} from "../lib/kilnApi";

const TAB_ORDER: readonly ImportSourceType[] = [
  "git",
  "local_dir",
  "zip",
  "template",
] as const;

interface ImportModalProps {
  open: boolean;
  onClose: () => void;
  onImported: (jobId: string, appId: string) => void;
}

export function ImportModal({ open, onClose, onImported }: ImportModalProps) {
  const { t, i18n } = useTranslation();
  const isEn = i18n.language === "en";

  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const tabRefs = useRef<Partial<Record<ImportSourceType, HTMLButtonElement | null>>>({});
  const mountedRef = useRef(true);
  const openRef = useRef(open);
  const submittingRef = useRef(false);

  const [tab, setTab] = useState<ImportSourceType>("git");
  const [gitUrl, setGitUrl] = useState("");
  const [localDir, setLocalDir] = useState("");
  const [zipPath, setZipPath] = useState("");
  const [templateId, setTemplateId] = useState("blank-web-vite");
  const [customName, setCustomName] = useState("");

  const [templates, setTemplates] = useState<BuiltinTemplateInfo[]>([]);
  const [templatesLoading, setTemplatesLoading] = useState(false);

  const [fieldError, setFieldError] = useState<ImportValidationError>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    openRef.current = open;
  }, [open]);

  useEffect(() => {
    submittingRef.current = submitting;
  }, [submitting]);

  const titleId = useId();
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
  }, [open]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const onDialogClose = () => {
      dialog.returnValue = "";
      if (open) {
        onClose();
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
  }, [open, onClose]);

  useEffect(() => {
    if (!open || templates.length > 0) return;
    let active = true;
    setTemplatesLoading(true);
    void listTemplates()
      .then((list) => {
        if (!active) return;
        setTemplates(list);
        if (list.length > 0 && !list.some((item) => item.id === templateId)) {
          setTemplateId(list[0].id);
        }
      })
      .catch(() => {
        // Leave empty; user can retry opening modal or inspect daemon health.
      })
      .finally(() => {
        if (active) setTemplatesLoading(false);
      });
    return () => {
      active = false;
    };
  }, [open, templates.length, templateId]);

  function selectTab(next: ImportSourceType) {
    setTab(next);
    setFieldError(null);
    setSubmitError(null);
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
        tab === "git"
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
    git: { icon: GlobeIcon, label: t("import.tabs.git") },
    local_dir: { icon: FolderIcon, label: t("import.tabs.local_dir") },
    zip: { icon: ArchiveIcon, label: t("import.tabs.zip") },
    template: { icon: LayersIcon, label: t("import.tabs.template") },
  };

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby={titleId}
      className="kiln-dialog"
      onCancel={(e) => {
        if (submitting) {
          e.preventDefault();
        }
      }}
      {...({ closedby: submitting ? "none" : "any" } as Record<string, string>)}
    >
      <div
        className="flex items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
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
        className="flex overflow-x-auto border-b px-3 sm:px-5"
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
              aria-selected={active}
              tabIndex={active ? 0 : -1}
              onClick={() => selectTab(item)}
              onKeyDown={(e) => handleTabKeyDown(e, item)}
              className="kiln-tab inline-flex shrink-0 items-center gap-1.5 px-3.5 py-3 text-xs font-semibold sm:text-sm"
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

        <div
          className="flex items-center justify-end gap-2.5 border-t px-5 py-3.5 sm:px-6"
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
            {submitting ? t("import.submitting") : t("import.submit")}
          </button>
        </div>
      </form>
    </dialog>
  );
}
