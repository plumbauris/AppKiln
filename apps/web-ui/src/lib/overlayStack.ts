export interface InertTarget {
  inert: boolean;
}

export interface OverlayStack {
  open(id: string): void;
  close(id: string): void;
  getSnapshot(): readonly string[];
  subscribe(listener: () => void): () => void;
  indexOf(id: string): number;
  isTop(id: string): boolean;
  isEmpty(): boolean;
  getZIndex(id: string, base?: number, step?: number): number;
}

export function createOverlayStack(): OverlayStack {
  let stack: string[] = [];
  const listeners = new Set<() => void>();

  const emit = () => {
    for (const listener of listeners) {
      listener();
    }
  };

  return {
    open(id: string) {
      const existingIdx = stack.indexOf(id);
      if (existingIdx === stack.length - 1 && existingIdx !== -1) {
        return;
      }
      stack = existingIdx === -1 ? [...stack, id] : [...stack.filter((x) => x !== id), id];
      emit();
    },

    close(id: string) {
      if (!stack.includes(id)) return;
      stack = stack.filter((x) => x !== id);
      emit();
    },

    getSnapshot() {
      return stack;
    },

    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },

    indexOf(id: string) {
      return stack.indexOf(id);
    },

    isTop(id: string) {
      return stack.length > 0 && stack[stack.length - 1] === id;
    },

    isEmpty() {
      return stack.length === 0;
    },

    getZIndex(id: string, base = 40, step = 10) {
      const idx = stack.indexOf(id);
      return base + Math.max(0, idx) * step;
    },
  };
}

/**
 * Synchronizes the `inert` state of `#fictil-main-content` and any lower stacked
 * overlays so the topmost overlay captures page interaction while keeping the
 * frameless desktop `<header>` chrome permanently draggable and clickable.
 */
export function syncOverlayInert(
  stack: OverlayStack,
  mainTarget: InertTarget | null,
  layerTargets: ReadonlyMap<string, InertTarget>,
): void {
  const hasAny = !stack.isEmpty();
  if (mainTarget) {
    mainTarget.inert = hasAny;
  }
  for (const [id, node] of layerTargets) {
    node.inert = !stack.isTop(id);
  }
}

export const STAGE_MAIN_CONTENT_ID = "fictil-main-content";
export const STAGE_OVERLAY_ROOT_ID = "fictil-stage-overlay";

export const stageOverlayStack = createOverlayStack();
