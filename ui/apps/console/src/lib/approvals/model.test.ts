// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  approvalText,
  listFrom,
  listOf,
  payloadText,
  plainText,
  refusalText,
  stateAt,
  stateView,
  whoText,
} from "./model.ts";

const NOW = Date.parse("2026-11-28T17:41:00Z");
const later = "2026-11-28T17:41:01Z";
const at = (state: string, expires_at = later) => ({ state, expires_at });

describe("which list a proposal is in", () => {
  it("an open one waits until its time, then it is expired whatever the server still says", () => {
    expect(listOf(at("open"), NOW)).toBe("waiting");
    expect(listOf(at("open", "2026-11-28T17:41:00Z"), NOW)).toBe("expired");
    expect(stateAt(at("open", "2026-11-28T17:41:00Z"), NOW)).toBe("expired");
    expect(listOf(at("expired"), NOW)).toBe("expired");
  });
  it("a decision stays one after its time, and an unknown state is not offered as waiting", () => {
    for (const state of ["approved", "applying", "applied", "failed", "rejected", "withdrawn", "parked"])
      expect(listOf(at(state, "2026-01-01T00:00:00Z"), NOW), state).toBe("decided");
    expect(stateView("parked")).toEqual({ word: "parked", tone: "plain" });
  });
});

describe("the list the address asks for", () => {
  it("is the one it names, and what waits otherwise", () => {
    expect(listFrom(new URLSearchParams("list=decided"))).toBe("decided");
    expect(listFrom(new URLSearchParams("list=expired&x=1"))).toBe("expired");
    for (const query of ["", "list=", "list=waiting", "list=Decided"])
      expect(listFrom(new URLSearchParams(query)), query).toBe("waiting");
  });
});

describe("the payload as text", () => {
  const text = (args: unknown) => payloadText({ held: "here", arguments: args } as Parameters<typeof payloadText>[0]);
  it("is the whole of the arguments, with hidden characters written out", () => {
    expect(text({ a: [1, 0.5, null, true] })).toBe(JSON.stringify({ a: [1, 0.5, null, true] }, null, 2));
    expect(text({ name: "a\u202eb\u200b" })).toBe('{\n  "name": "a\\u202eb\\u200b"\n}');
  });
  it("is nothing when it would not be exact, or is kept elsewhere", () => {
    expect(text({ deep: [{ n: 2 ** 53 }] })).toBeUndefined();
    expect(text({ n: Infinity })).toBeUndefined();
    expect(payloadText({ held: "storage", object: "o", bytes: 9, sha256: "x" })).toBeUndefined();
    expect(payloadText({ held: "elsewhere" } as unknown as Parameters<typeof payloadText>[0])).toBeUndefined();
  });
});

describe("an agent's text", () => {
  it("shows what would draw nothing or turn the text", () => {
    expect(plainText("ok\u2066x\u2028\u{e0041}")).toBe("ok\\u2066x\\u2028\\udb40\\udc41");
    for (const c of ["\u034f", "\u17b4", "\u17b5", "\u180b", "\u180c", "\u180d", "\u180f", "\u2800"])
      expect(plainText(`a${c}b`)).toBe(`a\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}b`);
    expect(plainText("Größe, 数量, naïve")).toBe("Größe, 数量, naïve");
  });
  it("names who it is, else gives the id", () => {
    expect(whoText({ id: "sp_1", name: "loader" })).toBe("loader");
    expect(whoText({ id: "sp_1", name: null })).toBe("sp_1");
  });
});

describe("what an approval came to", () => {
  const failed = { state: "failed", error_class: "KRISHIV_X" } as const;
  it("is the proposal as read again, once the answer came before the change", () => {
    for (const state of ["approved", "applying"] as const) {
      expect(approvalText({ state }, undefined)).toEqual({ text: "Approved. The change is being made.", tone: "ok" });
      expect(approvalText({ state }, { state: "open" }).text).toContain("being made");
      expect(approvalText({ state }, { state: "applying" }).text).toContain("being made");
      expect(approvalText({ state }, { state: "applied" })).toEqual({
        text: "Approved, and the change was made.",
        tone: "ok",
      });
      expect(approvalText({ state }, failed).text).toContain("not made (KRISHIV_X)");
      expect(approvalText({ state }, failed).tone).toBe("warn");
      expect(approvalText({ state }, { state: "expired" }).text).toContain("expired before the change was made");
      expect(approvalText({ state }, { state: "expired" }).tone).toBe("warn");
    }
  });
  it("is the answer when that already says how it ended", () => {
    expect(approvalText({ state: "applied" }, { state: "open" }).text).toContain("was made");
    expect(approvalText(failed, { state: "open" }).tone).toBe("warn");
  });
});

describe("a decision that did not go through", () => {
  const error = (status: number) => new ApiError(status, { code: "x", message: "Why.", support_id: "s-1" });
  it("is said by what is known of it", () => {
    expect(refusalText(error(409))).toContain("in the meantime");
    expect(refusalText(error(404))).toContain("in the meantime");
    expect(refusalText(error(403))).toContain("cannot decide");
    expect(refusalText(error(500))).toContain("may or may not");
    expect(refusalText(new TypeError("Failed to fetch"))).toContain("may or may not");
  });
});
