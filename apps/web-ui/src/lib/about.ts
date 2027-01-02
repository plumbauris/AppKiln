import type {
  AppMeta,
  DaemonStatus,
  RuntimeStatus,
  Settings,
  UpdateStateSnapshot,
} from "./fictilApi";

const RUNNING_APPS_CONFIRM_RE =
  /RUNNING_APPS_CONFIRM_REQUIRED:(\d+):([^\r\n]*)/;
const WINDOWS_DRIVE_PREFIX_RE = /^(?:\\\\\?\\)?([A-Za-z]:)(?:[\\/]|$)/;

const KB = 1024;
const MB = 1024 * 1024;

export interface DiagnosticsSummaryInput {
  appMeta: AppMeta | null;
  updateState: UpdateStateSnapshot | null;
  settings: Settings;
  status: DaemonStatus;
  runtimes: readonly RuntimeStatus[];
  appCount: number;
  runningAppCount: number;
}

/**
 * Returns true when an unskipped update is available or already downloaded and ready to install.
 */
export function hasActionableUpdate(
  state: UpdateStateSnapshot | null,
): boolean {
  if (!state || !state.availableRelease) {
    return false;
  }
  if (state.status !== "available" && state.status !== "ready_to_install") {
    return false;
  }
  return state.availableRelease.version !== state.skippedVersion;
}

/**
 * Returns true only while a background check or download is actively progressing.
 */
export function shouldPollUpdateState(
  state: UpdateStateSnapshot | null,
): boolean {
  return (
    state !== null &&
    (state.status === "checking" || state.status === "downloading")
  );
}

/**
 * Parses `RUNNING_APPS_CONFIRM_REQUIRED:<count>:<comma-separated names>`,
 * even when wrapped inside a Tauri/RPC error prefix.
 */
export function parseRunningAppsInstallError(
  rawError: string,
): { count: number; names: string[] } | null {
  const match = RUNNING_APPS_CONFIRM_RE.exec(rawError);
  if (!match) {
    return null;
  }
  const count = Number.parseInt(match[1], 10);
  if (!Number.isFinite(count) || count < 0) {
    return null;
  }
  const names = match[2]
    .split(",")
    .map((item) => item.trim())
    .filter((item) => item.length > 0);
  return { count, names };
}

function describeFictilRootDriveOnly(fictilRoot: string | null): string {
  const trimmed = fictilRoot?.trim();
  if (!trimmed) {
    return "not configured";
  }
  const driveMatch = WINDOWS_DRIVE_PREFIX_RE.exec(trimmed);
  if (driveMatch) {
    return `configured (${driveMatch[1].toUpperCase()})`;
  }
  return "configured";
}

/**
 * Builds a shareable diagnostics summary containing only safe version, platform,
 * daemon/gateway state, runtime versions, and app counts. Never includes secret
 * values, secret key names, API URLs, proxy credentials, or full file paths.
 */
export function buildDiagnosticsSummary(
  input: DiagnosticsSummaryInput,
): string {
  const appName = input.appMeta?.appName ?? "Fictil";
  const version =
    input.appMeta?.version ?? input.updateState?.currentVersion ?? "0.4.0";
  const channel =
    input.updateState?.channel ?? input.settings.updateChannel ?? "stable";
  const autoUpdate =
    input.updateState?.autoUpdateEnabled ??
    input.settings.autoUpdateEnabled ??
    true;
  const updateStatus = input.updateState?.status ?? "idle";
  const osPlatform = input.appMeta?.osPlatform ?? "windows";
  const buildArch = input.appMeta?.buildArch ?? "x86_64";
  const license = input.appMeta?.license ?? "Apache-2.0";

  const daemonLine =
    input.status.pid > 0
      ? `running (active clients: ${input.status.active_clients})`
      : "unavailable";
  const gatewayLine =
    input.status.gateway_port > 0
      ? `listening (127.0.0.1:${input.status.gateway_port})`
      : "unavailable";

  const installedRuntimes = input.runtimes
    .filter((rt) => rt.installed)
    .map((rt) => `${rt.kind} ${rt.installed_version ?? rt.version}`);
  const runtimesLine =
    installedRuntimes.length > 0 ? installedRuntimes.join(", ") : "none";

  return [
    `App: ${appName} v${version}`,
    `Update Channel: ${channel} (auto-check: ${autoUpdate ? "on" : "off"}, status: ${updateStatus})`,
    `Platform: ${osPlatform} ${buildArch}`,
    "Runtime Shell: Tauri v2",
    `License: ${license}`,
    `Daemon: ${daemonLine}`,
    `Gateway: ${gatewayLine}`,
    `FictilRoot: ${describeFictilRootDriveOnly(input.status.fictil_root)}`,
    `Runtimes: ${runtimesLine}`,
    `Apps: ${input.appCount} total, ${input.runningAppCount} running`,
    `Mirror Preset: ${input.settings.mirrorPreset}`,
    `System Proxy Inheritance: ${input.settings.inheritSystemProxy ? "on" : "off"}`,
  ].join("\n");
}

/**
 * Formats download progress as human-readable MB/KB text (e.g. `7.4 / 17.6 MB` or `4.2 MB`).
 */
export function formatByteProgress(
  downloaded: number,
  total: number | null,
): string {
  const safeDownloaded =
    Number.isFinite(downloaded) && downloaded > 0 ? downloaded : 0;
  const safeTotal =
    total !== null && Number.isFinite(total) && total > 0 ? total : null;

  if (safeTotal !== null) {
    if (safeTotal >= MB || safeDownloaded >= MB) {
      return `${(safeDownloaded / MB).toFixed(1)} / ${(safeTotal / MB).toFixed(1)} MB`;
    }
    return `${Math.round(safeDownloaded / KB)} / ${Math.round(safeTotal / KB)} KB`;
  }

  if (safeDownloaded >= MB) {
    return `${(safeDownloaded / MB).toFixed(1)} MB`;
  }
  return `${Math.round(safeDownloaded / KB)} KB`;
}

export type ReleaseNoteInline =
  | { kind: "text"; text: string }
  | { kind: "code"; text: string }
  | { kind: "strong"; children: ReleaseNoteInline[] };

export interface ReleaseNoteListItem {
  inlines: ReleaseNoteInline[];
  children: ReleaseNoteListItem[];
}

export type ReleaseNoteBlock =
  | { kind: "heading"; level: 1 | 2 | 3; inlines: ReleaseNoteInline[] }
  | { kind: "paragraph"; inlines: ReleaseNoteInline[] }
  | { kind: "list"; ordered: boolean; items: ReleaseNoteListItem[] }
  | { kind: "code"; text: string };

const CHECKSUMS_TAIL_RE =
  /(?:\n+---+\s*)?\n+#{1,6}\s+Checksums(?:\s*\(SHA-?256\))?[\s\S]*$/i;
const SECTION_HEADING_RE = /^(#{2,3})\s+(.+?)\s*$/;
const ZH_SECTION_TITLE_RE = /^(?:中文摘要|中文更新|更新摘要|中文说明)$/i;
const EN_SECTION_TITLE_RE = /^(?:English Summary|English Notes|English)$/i;
const UNORDERED_ITEM_RE = /^(\s*)[-*+]\s+(.*)$/;
const ORDERED_ITEM_RE = /^(\s*)\d+\.\s+(.*)$/;
const HEADING_LINE_RE = /^(#{1,6})\s+(.*)$/;
const HORIZONTAL_RULE_RE = /^\s*(?:---+|\*\*\*+|___+)\s*$/;

/**
 * Strips auto-appended SHA-256 checksum footers and, when bilingual Chinese/English
 * summary sections are both present, selects only the section matching `locale`.
 */
export function selectLocalizedReleaseNotes(
  rawNotes: string,
  locale: "zh-CN" | "en",
): string {
  const normalized = rawNotes.replace(/\r\n?/g, "\n").trim();
  if (!normalized) {
    return "";
  }
  const withoutChecksums = normalized.replace(CHECKSUMS_TAIL_RE, "").trim();
  if (!withoutChecksums) {
    return "";
  }

  const lines = withoutChecksums.split("\n");
  const sections: Array<{
    lang: "zh" | "en" | "other";
    startBody: number;
    headingLine: number;
  }> = [];

  for (let i = 0; i < lines.length; i += 1) {
    const match = SECTION_HEADING_RE.exec(lines[i].trim());
    if (!match) continue;
    const title = match[2].trim();
    if (ZH_SECTION_TITLE_RE.test(title)) {
      sections.push({ lang: "zh", headingLine: i, startBody: i + 1 });
    } else if (EN_SECTION_TITLE_RE.test(title)) {
      sections.push({ lang: "en", headingLine: i, startBody: i + 1 });
    } else if (sections.length > 0) {
      sections.push({ lang: "other", headingLine: i, startBody: i + 1 });
    }
  }

  const zhIdx = sections.findIndex((s) => s.lang === "zh");
  const enIdx = sections.findIndex((s) => s.lang === "en");
  if (zhIdx !== -1 && enIdx !== -1) {
    const targetIdx = locale === "en" ? enIdx : zhIdx;
    const start = sections[targetIdx].startBody;
    const end =
      targetIdx + 1 < sections.length
        ? sections[targetIdx + 1].headingLine
        : lines.length;
    const picked = lines.slice(start, end).join("\n").trim();
    if (picked) {
      return picked;
    }
  }

  return withoutChecksums;
}

function findMatchingDoubleStar(text: string, startAfterOpen: number): number {
  let i = startAfterOpen;
  while (i < text.length - 1) {
    if (text[i] === "`") {
      const closeTick = text.indexOf("`", i + 1);
      if (closeTick !== -1) {
        i = closeTick + 1;
        continue;
      }
    }
    if (text[i] === "*" && text[i + 1] === "*") {
      return i;
    }
    i += 1;
  }
  return -1;
}

function pushTextToken(out: ReleaseNoteInline[], text: string) {
  if (!text) return;
  const last = out[out.length - 1];
  if (last && last.kind === "text") {
    last.text += text;
  } else {
    out.push({ kind: "text", text });
  }
}

/**
 * Parses safe inline Markdown (`**bold**`, `` `code` ``, `[label](url)`) into
 * typed tokens without ever generating raw HTML.
 */
export function parseInlineMarkdown(
  raw: string,
  allowStrong = true,
): ReleaseNoteInline[] {
  const out: ReleaseNoteInline[] = [];
  let i = 0;

  while (i < raw.length) {
    if (raw[i] === "`") {
      const close = raw.indexOf("`", i + 1);
      if (close > i + 1) {
        out.push({ kind: "code", text: raw.slice(i + 1, close) });
        i = close + 1;
        continue;
      }
    }

    if (allowStrong && raw[i] === "*" && raw[i + 1] === "*") {
      const close = findMatchingDoubleStar(raw, i + 2);
      if (close > i + 2) {
        const inner = raw.slice(i + 2, close);
        out.push({
          kind: "strong",
          children: parseInlineMarkdown(inner, false),
        });
        i = close + 2;
        continue;
      }
    }

    if (raw[i] === "[") {
      const closeBracket = raw.indexOf("]", i + 1);
      if (closeBracket > i + 1 && raw[closeBracket + 1] === "(") {
        const closeParen = raw.indexOf(")", closeBracket + 2);
        if (closeParen > closeBracket + 2) {
          const label = raw.slice(i + 1, closeBracket);
          for (const token of parseInlineMarkdown(label, allowStrong)) {
            if (token.kind === "text") {
              pushTextToken(out, token.text);
            } else {
              out.push(token);
            }
          }
          i = closeParen + 1;
          continue;
        }
      }
    }

    pushTextToken(out, raw[i]);
    i += 1;
  }

  return out;
}

/**
 * Parses localized GitHub Release notes into semantic blocks (headings, paragraphs,
 * 2-level nested lists, and fenced code blocks) for safe React rendering.
 */
export function parseReleaseNotes(
  rawNotes: string,
  locale: "zh-CN" | "en",
): ReleaseNoteBlock[] {
  const source = selectLocalizedReleaseNotes(rawNotes, locale);
  if (!source) {
    return [];
  }

  const lines = source.split("\n");
  const blocks: ReleaseNoteBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed || HORIZONTAL_RULE_RE.test(trimmed)) {
      i += 1;
      continue;
    }

    if (trimmed.startsWith("```")) {
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !lines[i].trim().startsWith("```")) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) {
        i += 1;
      }
      const codeText = codeLines.join("\n").trimEnd();
      if (codeText) {
        blocks.push({ kind: "code", text: codeText });
      }
      continue;
    }

    const headingMatch = HEADING_LINE_RE.exec(trimmed);
    if (headingMatch) {
      const rawLevel = headingMatch[1].length;
      const level: 1 | 2 | 3 = rawLevel <= 2 ? 1 : rawLevel === 3 ? 2 : 3;
      blocks.push({
        kind: "heading",
        level,
        inlines: parseInlineMarkdown(headingMatch[2].trim()),
      });
      i += 1;
      continue;
    }

    const firstUnordered = UNORDERED_ITEM_RE.exec(line);
    const firstOrdered = firstUnordered ? null : ORDERED_ITEM_RE.exec(line);
    if (firstUnordered || firstOrdered) {
      const ordered = Boolean(firstOrdered);
      const baseIndent = (firstUnordered ?? firstOrdered)![1].length;
      const items: ReleaseNoteListItem[] = [];

      while (i < lines.length) {
        const cur = lines[i];
        if (!cur.trim()) {
          i += 1;
          break;
        }
        const uMatch = UNORDERED_ITEM_RE.exec(cur);
        const oMatch = uMatch ? null : ORDERED_ITEM_RE.exec(cur);
        const match = uMatch ?? oMatch;
        if (!match) {
          break;
        }
        const indent = match[1].length;
        const item: ReleaseNoteListItem = {
          inlines: parseInlineMarkdown(match[2].trim()),
          children: [],
        };
        if (indent > baseIndent && items.length > 0) {
          items[items.length - 1].children.push(item);
        } else {
          items.push(item);
        }
        i += 1;
      }

      if (items.length > 0) {
        blocks.push({ kind: "list", ordered, items });
      }
      continue;
    }

    const paraLines: string[] = [trimmed];
    i += 1;
    while (i < lines.length) {
      const next = lines[i];
      const nextTrimmed = next.trim();
      if (
        !nextTrimmed ||
        nextTrimmed.startsWith("```") ||
        HORIZONTAL_RULE_RE.test(nextTrimmed) ||
        HEADING_LINE_RE.test(nextTrimmed) ||
        UNORDERED_ITEM_RE.test(next) ||
        ORDERED_ITEM_RE.test(next)
      ) {
        break;
      }
      paraLines.push(nextTrimmed);
      i += 1;
    }
    blocks.push({
      kind: "paragraph",
      inlines: parseInlineMarkdown(paraLines.join(" ")),
    });
  }

  return blocks;
}
