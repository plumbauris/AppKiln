import { useCallback, useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AiProviderForm } from "./AiProviderForm";
import { CloseIcon } from "./Icons";
import { StageOverlay } from "./StageOverlay";
import { listSecretKeys } from "../lib/fictilApi";
import type { Settings } from "../lib/fictilApi";

export interface AiSettingsModalProps {
  open: boolean;
  settings: Settings;
  onClose: () => void;
  onSettingsChange: (next: Settings) => void;
  onSecretKeysChange?: (keys: string[]) => void;
}

export function AiSettingsModal({
  open,
  settings,
  onClose,
  onSettingsChange,
  onSecretKeysChange,
}: AiSettingsModalProps) {
  const { t } = useTranslation();
  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const wasOpenRef = useRef(false);
  const keysSeqRef = useRef(0);
  const onSecretKeysChangeRef = useRef(onSecretKeysChange);
  onSecretKeysChangeRef.current = onSecretKeysChange;

  const [configuredKeys, setConfiguredKeys] = useState<string[]>([]);
  const [saving, setSaving] = useState(false);
  const [resetToken, setResetToken] = useState(0);

  const titleId = useId();

  useEffect(() => {
    return () => {
      keysSeqRef.current += 1;
    };
  }, []);

  useEffect(() => {
    if (open) {
      if (!wasOpenRef.current) {
        wasOpenRef.current = true;
        setSaving(false);
        setResetToken((prev) => prev + 1);
        const seq = ++keysSeqRef.current;
        void listSecretKeys()
          .then((keys) => {
            if (seq === keysSeqRef.current) {
              setConfiguredKeys(keys);
              onSecretKeysChangeRef.current?.(keys);
            }
          })
          .catch(() => {
            if (seq === keysSeqRef.current) {
              setConfiguredKeys([]);
            }
          });
      }
    } else {
      wasOpenRef.current = false;
      keysSeqRef.current += 1;
      setSaving(false);
    }
  }, [open]);

  const handleConfiguredKeysChange = useCallback((keys: string[]) => {
    setConfiguredKeys(keys);
    onSecretKeysChangeRef.current?.(keys);
  }, []);

  return (
    <StageOverlay
      open={open}
      variant="dialog"
      canDismiss={!saving}
      lightDismiss
      labelledBy={titleId}
      initialFocusRef={titleRef}
      panelStyle={{ maxWidth: "min(780px, 100%)" }}
      onClose={onClose}
    >
      <div
        className="flex shrink-0 items-start justify-between gap-4 border-b px-5 py-4 sm:px-6"
        style={{ borderColor: "var(--fictil-border)" }}
      >
        <div>
          <h1 ref={titleRef} id={titleId} tabIndex={-1} className="text-lg font-bold tracking-tight">
            {t("aiSettings.title")}
          </h1>
          <p className="mt-0.5 text-xs leading-relaxed" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("aiSettings.subtitle")}
          </p>
        </div>
        <button
          type="button"
          disabled={saving}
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

      <AiProviderForm
        settings={settings}
        configuredKeys={configuredKeys}
        onSettingsChange={onSettingsChange}
        onConfiguredKeysChange={handleConfiguredKeysChange}
        onSavingChange={setSaving}
        onClose={onClose}
        resetToken={resetToken}
      />
    </StageOverlay>
  );
}
