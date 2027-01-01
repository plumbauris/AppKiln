import { describe, expect, it } from "vitest";
import en from "../i18n/locales/en.json";
import zhCN from "../i18n/locales/zh-CN.json";
import {
  disableWidget,
  enableWidget,
  listWidgets,
  openWidgetCompanion,
  setWidgetLayer,
  setWidgetLocked,
  updateWidgetLayout,
} from "../lib/fictilApi";

describe("M6 desktop widgets helpers and i18n", () => {
  it("keeps widget i18n entries populated in both zh-CN and en", () => {
    expect(zhCN.import.badges.desktopWidget).toBeTruthy();
    expect(en.import.badges.desktopWidget).toBeTruthy();
    expect(zhCN.widgets.actions.pinToDesktop).toBeTruthy();
    expect(en.widgets.actions.pinToDesktop).toBeTruthy();
    expect(zhCN.widgets.actions.switchToWindow).toBeTruthy();
    expect(en.widgets.actions.switchToWindow).toBeTruthy();
    expect(zhCN.widgets.surfaceStorageHint).toBeTruthy();
    expect(en.widgets.surfaceStorageHint).toBeTruthy();
  });

  it("handles browser preview runtime gracefully for widget bridges", async () => {
    await expect(listWidgets()).resolves.toEqual([]);
    await expect(enableWidget("notes")).rejects.toThrow(/desktop runtime/i);
    await expect(disableWidget("notes")).rejects.toThrow(/desktop runtime/i);
    await expect(
      updateWidgetLayout({ appId: "notes", width: 320, height: 240 }),
    ).rejects.toThrow(/desktop runtime/i);
    await expect(setWidgetLayer("notes", "top")).rejects.toThrow(
      /desktop runtime/i,
    );
    await expect(setWidgetLocked("notes", true)).rejects.toThrow(
      /desktop runtime/i,
    );
    await expect(openWidgetCompanion("notes")).rejects.toThrow(
      /desktop runtime/i,
    );
  });
});
