import { describe, expect, it } from "vitest";
import { createOverlayStack, syncOverlayInert } from "../lib/overlayStack";
import type { InertTarget } from "../lib/overlayStack";

describe("createOverlayStack & syncOverlayInert", () => {
  it("toggles main content inert for a single overlay open/close cycle", () => {
    const stack = createOverlayStack();
    const main: InertTarget = { inert: false };
    const layers = new Map<string, InertTarget>();
    const modal: InertTarget = { inert: false };

    expect(stack.isEmpty()).toBe(true);

    stack.open("import-modal");
    layers.set("import-modal", modal);
    syncOverlayInert(stack, main, layers);

    expect(stack.isEmpty()).toBe(false);
    expect(stack.isTop("import-modal")).toBe(true);
    expect(stack.getZIndex("import-modal")).toBe(40);
    expect(main.inert).toBe(true);
    expect(modal.inert).toBe(false);

    stack.close("import-modal");
    layers.delete("import-modal");
    syncOverlayInert(stack, main, layers);

    expect(stack.isEmpty()).toBe(true);
    expect(main.inert).toBe(false);
  });

  it("stacks nested overlays with ascending z-index and marks lower layers inert", () => {
    const stack = createOverlayStack();
    const main: InertTarget = { inert: false };
    const drawer: InertTarget = { inert: false };
    const secretsModal: InertTarget = { inert: false };
    const layers = new Map<string, InertTarget>();

    stack.open("onboarding-drawer");
    layers.set("onboarding-drawer", drawer);
    syncOverlayInert(stack, main, layers);

    expect(stack.isTop("onboarding-drawer")).toBe(true);
    expect(stack.getZIndex("onboarding-drawer")).toBe(40);
    expect(main.inert).toBe(true);
    expect(drawer.inert).toBe(false);

    // Open AppSecretsModal above OnboardingDrawer
    stack.open("secrets-modal");
    layers.set("secrets-modal", secretsModal);
    syncOverlayInert(stack, main, layers);

    expect(stack.isTop("onboarding-drawer")).toBe(false);
    expect(stack.isTop("secrets-modal")).toBe(true);
    expect(stack.getZIndex("onboarding-drawer")).toBe(40);
    expect(stack.getZIndex("secrets-modal")).toBe(50);
    expect(main.inert).toBe(true);
    expect(drawer.inert).toBe(true);
    expect(secretsModal.inert).toBe(false);

    // Close top modal: drawer becomes active again, main remains inert
    stack.close("secrets-modal");
    layers.delete("secrets-modal");
    syncOverlayInert(stack, main, layers);

    expect(stack.isTop("onboarding-drawer")).toBe(true);
    expect(main.inert).toBe(true);
    expect(drawer.inert).toBe(false);

    // Close drawer: main becomes interactive again
    stack.close("onboarding-drawer");
    layers.delete("onboarding-drawer");
    syncOverlayInert(stack, main, layers);

    expect(stack.isEmpty()).toBe(true);
    expect(main.inert).toBe(false);
  });

  it("promotes an already-open overlay to top without duplicating entries", () => {
    const stack = createOverlayStack();
    let notifications = 0;
    const unsubscribe = stack.subscribe(() => {
      notifications += 1;
    });

    stack.open("a");
    stack.open("b");
    expect(stack.getSnapshot()).toEqual(["a", "b"]);
    expect(notifications).toBe(2);

    // Re-opening current top is a no-op
    stack.open("b");
    expect(stack.getSnapshot()).toEqual(["a", "b"]);
    expect(notifications).toBe(2);

    // Re-opening lower item promotes it to top
    stack.open("a");
    expect(stack.getSnapshot()).toEqual(["b", "a"]);
    expect(stack.isTop("a")).toBe(true);
    expect(notifications).toBe(3);

    unsubscribe();
  });

  it("handles closing a lower overlay out-of-order cleanly", () => {
    const stack = createOverlayStack();
    const main: InertTarget = { inert: false };
    const lower: InertTarget = { inert: false };
    const upper: InertTarget = { inert: false };
    const layers = new Map<string, InertTarget>([
      ["lower", lower],
      ["upper", upper],
    ]);

    stack.open("lower");
    stack.open("upper");
    syncOverlayInert(stack, main, layers);
    expect(lower.inert).toBe(true);
    expect(upper.inert).toBe(false);

    stack.close("lower");
    layers.delete("lower");
    syncOverlayInert(stack, main, layers);

    expect(stack.getSnapshot()).toEqual(["upper"]);
    expect(stack.isTop("upper")).toBe(true);
    expect(main.inert).toBe(true);
    expect(upper.inert).toBe(false);
  });
});
