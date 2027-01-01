// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it, vi } from "vitest";
import { maySignOut, whileStill } from "./unsaved.ts";

it("signs out without a question when nothing is unsaved", () => {
  const ask = vi.fn();
  expect(maySignOut(ask, new EventTarget())).toBe(true);
  expect(ask).not.toHaveBeenCalled();
});

it.each([true, false])("asks when a page holds unsaved work, and does as answered: %s", (answer) => {
  const page = new EventTarget();
  page.addEventListener("beforeunload", (e) => e.preventDefault());
  const ask = vi.fn(() => answer);
  expect(maySignOut(ask, page)).toBe(answer);
  expect(ask).toHaveBeenCalledOnce();
});

it("lets nothing on the page be changed from the sign-out on, and gives it back only when that failed", async () => {
  const focus = vi.fn();
  const inner = { focus, shadowRoot: null } as unknown as Element;
  const activeElement = { shadowRoot: { activeElement: inner } } as unknown as Element;
  const dialog = { inert: false };
  const page = { activeElement, body: { inert: false }, querySelectorAll: () => [dialog] };
  const undo = vi.fn();
  // Node calls the listeners in the order they came; a browser calls a capturing one first.
  const start = <T>(end: () => Promise<T>) => {
    const keys = new EventTarget();
    const left = whileStill(end, page, keys);
    keys.addEventListener("keydown", undo);
    return { left, press: () => keys.dispatchEvent(new Event("keydown")) };
  };

  const failing = start(() => Promise.reject(new Error("down")));
  expect([page.body.inert, dialog.inert]).toEqual([true, true]);
  failing.press();
  expect(undo).not.toHaveBeenCalled();
  await expect(failing.left).rejects.toThrow("down");
  expect([page.body.inert, dialog.inert]).toEqual([false, false]);
  expect(focus).toHaveBeenCalledOnce();
  failing.press();
  expect(undo).toHaveBeenCalledOnce();

  const over = start(() => Promise.resolve(1));
  await expect(over.left).resolves.toBe(1);
  over.press();
  expect(page.body.inert).toBe(true);
  expect(undo).toHaveBeenCalledOnce();
});

it("stops the browser's own undo while the sign-out runs, and leaves it its other keys", async () => {
  const keys = new EventTarget();
  const page = { activeElement: null, body: { inert: false }, querySelectorAll: () => [] };
  const stopped = (type: string, init: object = {}) =>
    !keys.dispatchEvent(Object.assign(new Event(type, { cancelable: true }), init));
  let fail: (e: Error) => void = () => undefined;
  const left = whileStill(() => new Promise((_, no) => (fail = no)), page, keys);
  expect(stopped("keydown", { key: "z", ctrlKey: true })).toBe(true);
  expect(stopped("keydown", { key: "Z", metaKey: true, shiftKey: true })).toBe(true);
  expect(stopped("beforeinput", { inputType: "historyUndo" })).toBe(true);
  // A window that opens only now is not inert: what is pressed in it does nothing.
  const pressed = ["pointerdown", "mousedown", "click", "submit"];
  expect(pressed.map((type) => stopped(type))).toEqual([true, true, true, true]);
  expect(stopped("keydown", { key: "r", ctrlKey: true })).toBe(false);
  expect(stopped("keydown", { key: "z" })).toBe(false);
  fail(new Error("down"));
  await expect(left).rejects.toThrow("down");
  expect(stopped("keydown", { key: "z", ctrlKey: true })).toBe(false);
  expect(stopped("beforeinput", { inputType: "historyUndo" })).toBe(false);
  expect(pressed.map((type) => stopped(type))).toEqual([false, false, false, false]);
});
