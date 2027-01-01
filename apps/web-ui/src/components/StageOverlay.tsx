import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type {
  CSSProperties,
  PointerEvent as ReactPointerEvent,
  ReactNode,
  RefObject,
} from "react";
import { createPortal } from "react-dom";
import {
  STAGE_MAIN_CONTENT_ID,
  STAGE_OVERLAY_ROOT_ID,
  stageOverlayStack,
  syncOverlayInert,
} from "../lib/overlayStack";

const activeBackdropNodes = new Map<string, HTMLDivElement>();

function syncDocumentInert(): void {
  if (typeof document === "undefined") return;
  const mainEl = document.getElementById(STAGE_MAIN_CONTENT_ID) as HTMLElement | null;
  syncOverlayInert(stageOverlayStack, mainEl, activeBackdropNodes);
}

export interface StageOverlayProps {
  open: boolean;
  variant: "dialog" | "drawer";
  onClose: () => void;
  canDismiss?: boolean;
  lightDismiss?: boolean;
  labelledBy?: string;
  describedBy?: string;
  initialFocusRef?: RefObject<HTMLElement | null>;
  panelClassName?: string;
  panelStyle?: CSSProperties;
  children: ReactNode;
}

/**
 * Renders modals and right-docked drawers inside `#fictil-stage-overlay` strictly
 * below the frameless window titlebar (`<header>`), keeping the top bar always
 * crisp, draggable, and responsive while marking `#fictil-main-content` (and any
 * lower stacked overlay) `inert`.
 */
export function StageOverlay({
  open,
  variant,
  onClose,
  canDismiss = true,
  lightDismiss = variant === "dialog",
  labelledBy,
  describedBy,
  initialFocusRef,
  panelClassName,
  panelStyle,
  children,
}: StageOverlayProps) {
  const overlayId = useId();
  const backdropRef = useRef<HTMLDivElement | null>(null);
  const panelRef = useRef<HTMLDivElement | null>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const backdropPressRef = useRef(false);

  const onCloseRef = useRef(onClose);
  const canDismissRef = useRef(canDismiss);
  const initialFocusRefHolder = useRef(initialFocusRef);

  onCloseRef.current = onClose;
  canDismissRef.current = canDismiss;
  initialFocusRefHolder.current = initialFocusRef;

  const [portalHost, setPortalHost] = useState<HTMLElement | null>(() =>
    typeof document !== "undefined"
      ? document.getElementById(STAGE_OVERLAY_ROOT_ID)
      : null,
  );

  const stack = useSyncExternalStore(
    stageOverlayStack.subscribe,
    stageOverlayStack.getSnapshot,
    stageOverlayStack.getSnapshot,
  );

  // Resolve portal host in case the stage root mounted in the same commit.
  useLayoutEffect(() => {
    if (!open || typeof document === "undefined") return;
    const host = document.getElementById(STAGE_OVERLAY_ROOT_ID);
    if (host !== portalHost) {
      setPortalHost(host);
    }
  }, [open, portalHost]);

  // Register overlay in stack, toggle inert on main content + lower overlays,
  // and manage initial focus & focus restoration.
  useLayoutEffect(() => {
    if (!open || typeof document === "undefined") return;

    const prevActive =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    previousFocusRef.current = prevActive;

    stageOverlayStack.open(overlayId);
    if (backdropRef.current) {
      activeBackdropNodes.set(overlayId, backdropRef.current);
    }
    syncDocumentInert();

    const target = initialFocusRefHolder.current?.current ?? panelRef.current;
    if (target && !target.closest("[inert]")) {
      target.focus({ preventScroll: true });
    }

    return () => {
      stageOverlayStack.close(overlayId);
      activeBackdropNodes.delete(overlayId);
      syncDocumentInert();

      const restoreTarget = previousFocusRef.current;
      previousFocusRef.current = null;
      if (
        restoreTarget &&
        restoreTarget.isConnected &&
        !restoreTarget.closest("[inert]")
      ) {
        restoreTarget.focus({ preventScroll: true });
      }
    };
  }, [open, overlayId]);

  // Keep backdrop node registered and focus intact if portalHost changed while open.
  useLayoutEffect(() => {
    if (!open || typeof document === "undefined") return;
    if (backdropRef.current) {
      activeBackdropNodes.set(overlayId, backdropRef.current);
      syncDocumentInert();
    }
    if (
      stageOverlayStack.isTop(overlayId) &&
      panelRef.current &&
      !panelRef.current.contains(document.activeElement)
    ) {
      const target = initialFocusRefHolder.current?.current ?? panelRef.current;
      if (target && !target.closest("[inert]")) {
        target.focus({ preventScroll: true });
      }
    }
  }, [open, overlayId, portalHost]);

  // Topmost-only Escape dismissal.
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (event.defaultPrevented || event.isComposing) return;
      if (!stageOverlayStack.isTop(overlayId)) return;
      event.preventDefault();
      if (!canDismissRef.current) return;
      onCloseRef.current();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, overlayId]);

  if (!open) {
    return null;
  }

  const stackIndex = stack.indexOf(overlayId);
  const zIndex = 40 + (stackIndex === -1 ? stack.length : stackIndex) * 10;
  const positionClass = portalHost ? "absolute inset-0" : "fixed inset-0";
  const layoutClass =
    variant === "drawer"
      ? "flex justify-end"
      : "flex items-center justify-center p-4 sm:p-6";

  const handleBackdropPointerDown = (
    event: ReactPointerEvent<HTMLDivElement>,
  ) => {
    if (event.button !== 0) {
      backdropPressRef.current = false;
      return;
    }
    backdropPressRef.current = event.target === event.currentTarget;
  };

  const handleBackdropPointerUp = (
    event: ReactPointerEvent<HTMLDivElement>,
  ) => {
    const startedOnBackdrop = backdropPressRef.current;
    backdropPressRef.current = false;
    if (
      startedOnBackdrop &&
      event.target === event.currentTarget &&
      lightDismiss &&
      canDismiss &&
      stageOverlayStack.isTop(overlayId)
    ) {
      onClose();
    }
  };

  const overlayNode = (
    <div
      ref={backdropRef}
      data-fictil-stage-overlay={variant}
      className={`fictil-stage-backdrop pointer-events-auto ${positionClass} ${layoutClass}`}
      style={{ zIndex }}
      onPointerDown={handleBackdropPointerDown}
      onPointerUp={handleBackdropPointerUp}
      onPointerCancel={() => {
        backdropPressRef.current = false;
      }}
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={labelledBy}
        aria-describedby={describedBy}
        tabIndex={-1}
        className={`${
          variant === "drawer"
            ? "fictil-drawer fictil-stage-panel-drawer"
            : "fictil-dialog fictil-stage-panel-dialog"
        }${panelClassName ? ` ${panelClassName}` : ""}`}
        style={panelStyle}
      >
        {children}
      </div>
    </div>
  );

  if (portalHost) {
    return createPortal(overlayNode, portalHost);
  }
  if (typeof document !== "undefined" && document.body) {
    return createPortal(overlayNode, document.body);
  }
  return overlayNode;
}
