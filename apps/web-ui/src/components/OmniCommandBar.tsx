import { useId, useMemo, useRef } from "react";
import type { FormEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  ArchiveIcon,
  CloseIcon,
  FolderIcon,
  GlobeIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
} from "./Icons";
import { classifyHomeOmniAction } from "../lib/homeView";
import type { HomeOmniAction } from "../lib/homeView";

export interface OmniCommandBarProps {
  value: string;
  onChange: (next: string) => void;
  submitting: boolean;
  elapsedSec: number;
  error: string | null;
  onSubmitImport: (
    action: Extract<HomeOmniAction, { kind: "git" | "local_dir" | "zip" }>,
  ) => void;
  onOpenImportModal: () => void;
}

export function OmniCommandBar({
  value,
  onChange,
  submitting,
  elapsedSec,
  error,
  onSubmitImport,
  onOpenImportModal,
}: OmniCommandBarProps) {
  const { t } = useTranslation();
  const inputRef = useRef<HTMLInputElement | null>(null);
  const messageId = useId();

  const action = useMemo(() => classifyHomeOmniAction(value), [value]);
  const isImportAction =
    action.kind === "git" ||
    action.kind === "local_dir" ||
    action.kind === "zip";
  const validationError = isImportAction ? action.error : null;
  const displayError = validationError
    ? t(`import.errors.${validationError}`)
    : error;
  const hasError = Boolean(displayError) && !submitting;

  const LeadingIcon =
    action.kind === "git"
      ? GlobeIcon
      : action.kind === "local_dir"
        ? FolderIcon
        : action.kind === "zip"
          ? ArchiveIcon
          : SearchIcon;

  const importActionLabel =
    action.kind === "git"
      ? t("home.omni.importGitAction")
      : action.kind === "local_dir"
        ? t("home.omni.importDirAction")
        : action.kind === "zip"
          ? t("home.omni.importZipAction")
          : null;

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!isImportAction || action.error !== null || submitting) {
      return;
    }
    onSubmitImport(action);
  }

  function handleClear() {
    onChange("");
    inputRef.current?.focus();
  }

  return (
    <div className="space-y-2">
      <div className="flex flex-col gap-2.5 sm:flex-row sm:items-center">
        <form onSubmit={handleSubmit} className="min-w-0 flex-1">
          <div
            className="fictil-omni-shell flex min-h-12 items-center gap-2.5 rounded-2xl px-3.5 py-1.5"
            data-invalid={hasError ? "true" : undefined}
          >
            <LeadingIcon
              className="h-[18px] w-[18px] shrink-0 transition-colors"
              style={{
                color: isImportAction
                  ? "var(--fictil-accent)"
                  : "var(--fictil-ink-muted)",
              }}
            />

            <input
              ref={inputRef}
              type="text"
              value={value}
              readOnly={submitting}
              onChange={(event) => onChange(event.target.value)}
              aria-label={t("home.omni.label")}
              aria-invalid={hasError ? true : undefined}
              aria-describedby={hasError || submitting ? messageId : undefined}
              placeholder={t("home.omni.placeholder")}
              spellCheck={false}
              autoComplete="off"
              className="min-w-0 flex-1 bg-transparent py-1.5 text-sm placeholder:text-[var(--fictil-ink-muted)] placeholder:opacity-100"
              style={{ color: "var(--fictil-ink)" }}
            />

            {value.length > 0 && !submitting && (
              <button
                type="button"
                onClick={handleClear}
                aria-label={t("home.omni.clear")}
                title={t("home.omni.clear")}
                className="fictil-win-btn flex h-7 w-7 shrink-0 items-center justify-center rounded-lg"
              >
                <CloseIcon className="h-3.5 w-3.5" />
              </button>
            )}

            {isImportAction && importActionLabel && (
              <button
                type="submit"
                disabled={submitting || Boolean(action.error)}
                className="inline-flex h-8 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-xl px-3 text-xs font-semibold transition disabled:cursor-not-allowed disabled:opacity-55"
                style={{
                  backgroundColor: "var(--fictil-accent)",
                  color: "var(--fictil-accent-ink)",
                }}
              >
                {submitting && <RefreshIcon className="h-3.5 w-3.5 motion-safe:animate-spin" />}
                <span>{importActionLabel}</span>
              </button>
            )}
          </div>
        </form>

        <button
          type="button"
          onClick={onOpenImportModal}
          className="fictil-surface-elevated inline-flex min-h-12 shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-2xl px-4 text-sm font-semibold"
          style={{ color: "var(--fictil-ink)" }}
        >
          <PlusIcon className="h-4 w-4" style={{ color: "var(--fictil-accent)" }} />
          <span>{t("home.omni.moreImportCta")}</span>
        </button>
      </div>

      {submitting ? (
        <p
          id={messageId}
          className="flex items-center gap-2 px-1 text-xs"
          style={{ color: "var(--fictil-ink-muted)" }}
        >
          <RefreshIcon
            className="h-3.5 w-3.5 shrink-0 motion-safe:animate-spin"
            style={{ color: "var(--fictil-accent)" }}
          />
          <span role="status" aria-live="polite" className="visually-hidden">
            {t("pill.omni.importing")}
          </span>
          <span aria-hidden="true">
            {t("home.omni.importingStatus", { seconds: elapsedSec })}
          </span>
        </p>
      ) : displayError ? (
        <p
          id={messageId}
          role="alert"
          className="flex items-start gap-1.5 px-1 text-xs"
          style={{ color: "var(--fictil-danger)" }}
        >
          <AlertIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
          <span className="min-w-0 break-words">{displayError}</span>
        </p>
      ) : null}
    </div>
  );
}
