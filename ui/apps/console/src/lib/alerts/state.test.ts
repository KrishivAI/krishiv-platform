// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { alertView, stateView } from "./state.ts";

describe("stateView", () => {
  it.each([
    ["ok", "OK", "ok"],
    ["triggered", "Triggered", "err"],
    ["no_data", "No data", "warn"],
    ["error", "Error", "warn"],
    ["pending", "Not evaluated yet", "info"],
    ["snoozed", "snoozed", "plain"],
  ])("%s", (state, word, tone) => {
    expect(stateView(state)).toEqual({ word, tone });
  });
});

describe("alertView", () => {
  it("says Off for an alert that is off, whatever it last was", () => {
    expect(alertView({ enabled: false, state: "triggered" })).toEqual({ word: "Off", tone: "plain" });
    expect(alertView({ enabled: true, state: "triggered" }).word).toBe("Triggered");
  });
});
