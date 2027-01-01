import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { PointerEvent as ReactPointerEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertIcon,
  CloseIcon,
  PencilIcon,
  RefreshIcon,
  SquareIcon,
  TrashIcon,
  UndoIcon,
} from "./Icons";
import { StageOverlay } from "./StageOverlay";
import {
  normalizeAnnotationBox,
  stripDataUrlPrefix,
} from "../lib/fictilApi";
import type { Point, RectBox } from "../lib/fictilApi";

type AnnotationTool = "box" | "brush";

type AnnotationStroke =
  | { kind: "box"; box: RectBox }
  | { kind: "brush"; points: Point[] };

const ANNOTATION_COLOR = "#dc2626";
const DISPLAY_STROKE_PX = 3;

interface ScreenshotAnnotatorProps {
  open: boolean;
  screenshotBase64: string;
  width?: number;
  height?: number;
  onClose: () => void;
  onApply: (annotatedBase64: string) => void;
}

function drawStroke(
  ctx: CanvasRenderingContext2D,
  stroke: AnnotationStroke,
  scaleX: number,
  scaleY: number,
  lineWidthPx: number,
) {
  ctx.save();
  ctx.strokeStyle = ANNOTATION_COLOR;
  ctx.lineWidth = lineWidthPx;
  ctx.lineCap = "round";
  ctx.lineJoin = "round";

  if (stroke.kind === "box") {
    const x = stroke.box.x * scaleX;
    const y = stroke.box.y * scaleY;
    const w = stroke.box.width * scaleX;
    const h = stroke.box.height * scaleY;
    ctx.fillStyle = "rgb(220 38 38 / 0.10)";
    ctx.fillRect(x, y, w, h);
    ctx.strokeRect(x, y, w, h);
  } else if (stroke.points.length > 0) {
    ctx.beginPath();
    const first = stroke.points[0];
    ctx.moveTo(first.x * scaleX, first.y * scaleY);
    if (stroke.points.length === 1) {
      ctx.lineTo(first.x * scaleX + 0.1, first.y * scaleY + 0.1);
    } else {
      for (let i = 1; i < stroke.points.length; i += 1) {
        ctx.lineTo(stroke.points[i].x * scaleX, stroke.points[i].y * scaleY);
      }
    }
    ctx.stroke();
  }
  ctx.restore();
}

export function ScreenshotAnnotator({
  open,
  screenshotBase64,
  width,
  height,
  onClose,
  onApply,
}: ScreenshotAnnotatorProps) {
  const { t } = useTranslation();

  const titleRef = useRef<HTMLHeadingElement | null>(null);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const imageRef = useRef<HTMLImageElement | null>(null);
  const activePointerIdRef = useRef<number | null>(null);
  const dragStartRef = useRef<Point | null>(null);
  const draftStrokeRef = useRef<AnnotationStroke | null>(null);

  const [tool, setTool] = useState<AnnotationTool>("box");
  const [strokes, setStrokes] = useState<AnnotationStroke[]>([]);
  const [draftStroke, setDraftStroke] = useState<AnnotationStroke | null>(null);
  const [imageSize, setImageSize] = useState<{ width: number; height: number }>({
    width: width && width > 0 ? width : 0,
    height: height && height > 0 ? height : 0,
  });
  const [displaySize, setDisplaySize] = useState<{ width: number; height: number }>({
    width: 0,
    height: 0,
  });
  const [imageLoaded, setImageLoaded] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);
  const [exporting, setExporting] = useState(false);

  const titleId = useId();

  // Reset annotator drawing state when opening or switching screenshots.
  useEffect(() => {
    if (open) {
      setTool("box");
      setStrokes([]);
      draftStrokeRef.current = null;
      setDraftStroke(null);
      setExportError(null);
      setExporting(false);
    } else {
      draftStrokeRef.current = null;
      setDraftStroke(null);
    }
  }, [open, screenshotBase64]);

  // Load base screenshot image.
  useEffect(() => {
    if (!open) return;
    const cleanBase64 = stripDataUrlPrefix(screenshotBase64);
    if (!cleanBase64) {
      imageRef.current = null;
      setImageLoaded(false);
      setLoadError(t("annotator.loadError"));
      return;
    }

    let cancelled = false;
    setImageLoaded(false);
    setLoadError(null);
    const img = new Image();
    img.onload = () => {
      if (cancelled) return;
      imageRef.current = img;
      const natW = img.naturalWidth || width || 1;
      const natH = img.naturalHeight || height || 1;
      setImageSize({ width: natW, height: natH });
      setImageLoaded(true);
    };
    img.onerror = () => {
      if (cancelled) return;
      imageRef.current = null;
      setImageLoaded(false);
      setLoadError(t("annotator.loadError"));
    };
    img.src = `data:image/png;base64,${cleanBase64}`;

    return () => {
      cancelled = true;
    };
  }, [open, screenshotBase64, width, height, t]);

  // Compute responsive display size preserving aspect ratio.
  const recomputeDisplaySize = useCallback(() => {
    const stage = stageRef.current;
    if (!stage || imageSize.width <= 0 || imageSize.height <= 0) return;
    const availW = Math.max(stage.clientWidth - 4, 160);
    const maxH = Math.max(window.innerHeight * 0.56, 220);
    const ratio = Math.min(availW / imageSize.width, maxH / imageSize.height, 1.5);
    const nextW = Math.max(1, Math.round(imageSize.width * ratio));
    const nextH = Math.max(1, Math.round(imageSize.height * ratio));
    setDisplaySize((prev) =>
      prev.width === nextW && prev.height === nextH ? prev : { width: nextW, height: nextH },
    );
  }, [imageSize.width, imageSize.height]);

  useEffect(() => {
    if (!open || !imageLoaded) return;
    recomputeDisplaySize();
    const stage = stageRef.current;
    if (!stage || typeof ResizeObserver === "undefined") {
      window.addEventListener("resize", recomputeDisplaySize);
      return () => window.removeEventListener("resize", recomputeDisplaySize);
    }
    const observer = new ResizeObserver(recomputeDisplaySize);
    observer.observe(stage);
    return () => observer.disconnect();
  }, [open, imageLoaded, recomputeDisplaySize]);

  // Render HiDPI canvas whenever image, size, or strokes change.
  useEffect(() => {
    const canvas = canvasRef.current;
    const img = imageRef.current;
    if (!open || !imageLoaded || !canvas || !img) return;
    if (displaySize.width <= 0 || displaySize.height <= 0) return;

    const dpr = Math.max(window.devicePixelRatio || 1, 1);
    const targetW = Math.round(displaySize.width * dpr);
    const targetH = Math.round(displaySize.height * dpr);
    if (canvas.width !== targetW || canvas.height !== targetH) {
      canvas.width = targetW;
      canvas.height = targetH;
    }

    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, displaySize.width, displaySize.height);
    ctx.drawImage(img, 0, 0, displaySize.width, displaySize.height);

    const scaleX = displaySize.width / imageSize.width;
    const scaleY = displaySize.height / imageSize.height;

    for (const stroke of strokes) {
      drawStroke(ctx, stroke, scaleX, scaleY, DISPLAY_STROKE_PX);
    }
    if (draftStroke) {
      drawStroke(ctx, draftStroke, scaleX, scaleY, DISPLAY_STROKE_PX);
    }
  }, [open, imageLoaded, displaySize, imageSize, strokes, draftStroke]);

  // Keyboard shortcuts while open (R box, B brush, Ctrl/Cmd+Z undo).
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      ) {
        return;
      }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "z") {
        event.preventDefault();
        setStrokes((prev) => prev.slice(0, -1));
        return;
      }
      if (!event.ctrlKey && !event.metaKey && !event.altKey) {
        const key = event.key.toLowerCase();
        if (key === "r") {
          setTool("box");
        } else if (key === "b") {
          setTool("brush");
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open]);

  function toImagePoint(event: ReactPointerEvent<HTMLCanvasElement>): Point | null {
    const canvas = canvasRef.current;
    if (!canvas || imageSize.width <= 0 || imageSize.height <= 0) return null;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const nx = Math.min(Math.max((event.clientX - rect.left) / rect.width, 0), 1);
    const ny = Math.min(Math.max((event.clientY - rect.top) / rect.height, 0), 1);
    return {
      x: nx * imageSize.width,
      y: ny * imageSize.height,
    };
  }

  function handlePointerDown(event: ReactPointerEvent<HTMLCanvasElement>) {
    if (!imageLoaded || exporting) return;
    if (event.pointerType === "mouse" && event.button !== 0) return;
    const pt = toImagePoint(event);
    if (!pt) return;

    event.currentTarget.setPointerCapture(event.pointerId);
    activePointerIdRef.current = event.pointerId;
    dragStartRef.current = pt;

    const nextDraft: AnnotationStroke =
      tool === "box"
        ? {
            kind: "box",
            box: { x: pt.x, y: pt.y, width: 0, height: 0 },
          }
        : {
            kind: "brush",
            points: [pt],
          };
    draftStrokeRef.current = nextDraft;
    setDraftStroke(nextDraft);
  }

  function handlePointerMove(event: ReactPointerEvent<HTMLCanvasElement>) {
    if (activePointerIdRef.current !== event.pointerId) return;
    const pt = toImagePoint(event);
    if (!pt) return;

    if (tool === "box") {
      const start = dragStartRef.current;
      if (!start) return;
      const nextDraft: AnnotationStroke = {
        kind: "box",
        box: {
          x: Math.min(start.x, pt.x),
          y: Math.min(start.y, pt.y),
          width: Math.abs(pt.x - start.x),
          height: Math.abs(pt.y - start.y),
        },
      };
      draftStrokeRef.current = nextDraft;
      setDraftStroke(nextDraft);
    } else {
      const current = draftStrokeRef.current;
      const nextDraft: AnnotationStroke =
        current && current.kind === "brush"
          ? { kind: "brush", points: [...current.points, pt] }
          : { kind: "brush", points: [pt] };
      draftStrokeRef.current = nextDraft;
      setDraftStroke(nextDraft);
    }
  }

  function finishPointer(event: ReactPointerEvent<HTMLCanvasElement>, commit: boolean) {
    if (activePointerIdRef.current !== event.pointerId) return;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    const start = dragStartRef.current;
    const finished = draftStrokeRef.current;
    activePointerIdRef.current = null;
    dragStartRef.current = null;
    draftStrokeRef.current = null;
    setDraftStroke(null);

    if (!commit) {
      return;
    }

    if (tool === "box" && start) {
      const pt = toImagePoint(event);
      if (pt) {
        const normalized = normalizeAnnotationBox(start, pt, imageSize);
        if (normalized) {
          setStrokes((prev) => [...prev, { kind: "box", box: normalized }]);
        }
      }
    } else if (
      tool === "brush" &&
      finished &&
      finished.kind === "brush" &&
      finished.points.length > 0
    ) {
      setStrokes((prev) => [...prev, finished]);
    }
  }

  function handleApply() {
    const img = imageRef.current;
    if (!img || !imageLoaded || exporting) return;
    setExportError(null);
    setExporting(true);
    try {
      const offscreen = document.createElement("canvas");
      offscreen.width = imageSize.width;
      offscreen.height = imageSize.height;
      const ctx = offscreen.getContext("2d");
      if (!ctx) {
        throw new Error(t("annotator.exportError"));
      }
      ctx.drawImage(img, 0, 0, imageSize.width, imageSize.height);
      const scaleRatio = displaySize.width > 0 ? imageSize.width / displaySize.width : 1;
      const nativeLineWidth = Math.max(DISPLAY_STROKE_PX, DISPLAY_STROKE_PX * scaleRatio);
      for (const stroke of strokes) {
        drawStroke(ctx, stroke, 1, 1, nativeLineWidth);
      }
      const rawBase64 = stripDataUrlPrefix(offscreen.toDataURL("image/png"));
      if (!rawBase64) {
        throw new Error(t("annotator.exportError"));
      }
      onApply(rawBase64);
      onClose();
    } catch {
      setExportError(t("annotator.exportError"));
    } finally {
      setExporting(false);
    }
  }

  return (
    <StageOverlay
      open={open}
      variant="dialog"
      canDismiss={!exporting}
      lightDismiss
      labelledBy={titleId}
      initialFocusRef={titleRef}
      onClose={onClose}
      panelStyle={{ maxWidth: "min(860px, 100%)" }}
    >
      <div
        className="flex shrink-0 items-start justify-between gap-3 border-b px-5 py-4"
        style={{ borderColor: "var(--fictil-border)" }}
      >
        <div className="min-w-0">
          <h1
            ref={titleRef}
            id={titleId}
            tabIndex={-1}
            className="text-base font-bold tracking-tight"
          >
            {t("annotator.title")}
          </h1>
          <p className="mt-0.5 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("annotator.subtitle")}
          </p>
        </div>
        <button
          type="button"
          disabled={exporting}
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

      {/* Toolbar */}
      <div
        className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-5 py-2.5"
        style={{
          borderColor: "var(--fictil-border)",
          backgroundColor: "var(--fictil-surface-muted)",
        }}
      >
        <div
          role="group"
          aria-label={t("annotator.toolGroupLabel")}
          className="flex items-center gap-1 rounded-xl border p-0.5"
          style={{
            borderColor: "var(--fictil-border)",
            backgroundColor: "var(--fictil-surface)",
          }}
        >
          {(
            [
              { id: "box", label: t("annotator.toolBox"), icon: <SquareIcon className="h-3.5 w-3.5" /> },
              { id: "brush", label: t("annotator.toolBrush"), icon: <PencilIcon className="h-3.5 w-3.5" /> },
            ] as const
          ).map((item) => {
            const active = tool === item.id;
            return (
              <button
                key={item.id}
                type="button"
                aria-pressed={active}
                disabled={exporting}
                onClick={() => setTool(item.id)}
                className="inline-flex min-h-8 items-center gap-1.5 rounded-lg px-3 py-1 text-xs font-semibold transition disabled:opacity-60"
                style={
                  active
                    ? {
                        backgroundColor: "var(--fictil-danger)",
                        color: "var(--fictil-danger-ink)",
                      }
                    : {
                        color: "var(--fictil-ink-muted)",
                      }
                }
              >
                {item.icon}
                <span>{item.label}</span>
              </button>
            );
          })}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <span className="text-[11px] font-medium" style={{ color: "var(--fictil-ink-muted)" }}>
            {t("annotator.strokeCount", { count: strokes.length })}
          </span>
          <button
            type="button"
            disabled={strokes.length === 0 || exporting}
            onClick={() => setStrokes((prev) => prev.slice(0, -1))}
            className="inline-flex min-h-8 items-center gap-1 rounded-lg border px-2.5 py-1 text-xs font-medium transition disabled:opacity-50"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
            }}
          >
            <UndoIcon className="h-3.5 w-3.5" />
            <span>{t("annotator.undo")}</span>
          </button>
          <button
            type="button"
            disabled={strokes.length === 0 || exporting}
            onClick={() => {
              setStrokes([]);
              draftStrokeRef.current = null;
              setDraftStroke(null);
            }}
            className="inline-flex min-h-8 items-center gap-1 rounded-lg border px-2.5 py-1 text-xs font-medium transition disabled:opacity-50"
            style={{
              borderColor: "var(--fictil-border)",
              backgroundColor: "var(--fictil-surface)",
              color: "var(--fictil-danger)",
            }}
          >
            <TrashIcon className="h-3.5 w-3.5" />
            <span>{t("annotator.clear")}</span>
          </button>
        </div>
      </div>

      {/* Canvas Stage */}
      <div
        ref={stageRef}
        className="fictil-scroll flex min-h-[240px] flex-1 items-center justify-center overflow-auto p-4"
        style={{ backgroundColor: "var(--fictil-bg)" }}
      >
        {loadError ? (
          <div
            role="alert"
            className="flex items-center gap-2 rounded-xl border px-4 py-3 text-xs font-medium"
            style={{
              borderColor: "var(--fictil-danger)",
              backgroundColor: "var(--fictil-danger-soft)",
              color: "var(--fictil-danger)",
            }}
          >
            <AlertIcon className="h-4 w-4 shrink-0" />
            <span>{loadError}</span>
          </div>
        ) : !imageLoaded ? (
          <div className="flex items-center gap-2 text-xs" style={{ color: "var(--fictil-ink-muted)" }}>
            <RefreshIcon className="h-4 w-4 animate-spin" style={{ color: "var(--fictil-accent)" }} />
            <span>{t("annotator.loading")}</span>
          </div>
        ) : (
          <canvas
            ref={canvasRef}
            className="fictil-canvas rounded-lg border shadow-sm"
            style={{
              width: displaySize.width > 0 ? `${displaySize.width}px` : "auto",
              height: displaySize.height > 0 ? `${displaySize.height}px` : "auto",
              borderColor: "var(--fictil-border-strong)",
            }}
            aria-label={t("companion.context.screenshotAlt")}
            onPointerDown={handlePointerDown}
            onPointerMove={handlePointerMove}
            onPointerUp={(e) => finishPointer(e, true)}
            onPointerCancel={(e) => finishPointer(e, false)}
          />
        )}
      </div>

      {/* Footer */}
      <div
        className="shrink-0 space-y-2 border-t px-5 py-3"
        style={{
          borderColor: "var(--fictil-border)",
          backgroundColor: "var(--fictil-surface)",
        }}
      >
        <div className="min-h-5">
          {exportError ? (
            <p
              role="alert"
              className="flex items-center gap-1.5 text-xs font-medium"
              style={{ color: "var(--fictil-danger)" }}
            >
              <AlertIcon className="h-3.5 w-3.5 shrink-0" />
              <span>{exportError}</span>
            </p>
          ) : (
            <p className="text-[11px]" style={{ color: "var(--fictil-ink-muted)" }}>
              {t("annotator.shortcutsHint")}
            </p>
          )}
        </div>

        <div className="flex items-center justify-end gap-2">
          <button
            type="button"
            disabled={exporting}
            onClick={onClose}
            className="min-h-9 rounded-xl border px-4 py-1.5 text-xs font-semibold transition disabled:opacity-60"
            style={{
              borderColor: "var(--fictil-border-strong)",
              backgroundColor: "var(--fictil-surface)",
            }}
          >
            {t("common.cancel")}
          </button>
          <button
            type="button"
            disabled={exporting || !imageLoaded || Boolean(loadError)}
            onClick={handleApply}
            className="min-h-9 rounded-xl px-4 py-1.5 text-xs font-semibold transition disabled:opacity-60"
            style={{
              backgroundColor: "var(--fictil-accent)",
              color: "var(--fictil-accent-ink)",
            }}
          >
            {exporting ? t("annotator.applying") : t("annotator.apply")}
          </button>
        </div>
      </div>
    </StageOverlay>
  );
}
