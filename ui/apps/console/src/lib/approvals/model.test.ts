// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  endingOf,
  newest,
  operationWords,
  payloadText,
  plainText,
  refusal,
  stateAt,
  stateView,
  whoText,
} from "./model.ts";

const NOW = Date.parse("2026-11-28T17:41:00Z");
const later = "2026-11-28T17:41:01Z";
const at = (state: string, expires_at = later) => ({ state, expires_at });

describe("the state now", () => {
  it("an open one waits until its time, then it is expired whatever the server still says", () => {
    expect(stateAt(at("open"), NOW)).toBe("open");
    expect(stateAt(at("open", "2026-11-28T17:41:00Z"), NOW)).toBe("expired");
  });
  it("a decision stays one after its time, and an unknown state is shown as it is", () => {
    for (const state of ["approved", "applying", "applied", "failed", "rejected", "withdrawn", "parked"])
      expect(stateAt(at(state, "2026-01-01T00:00:00Z"), NOW), state).toBe(state);
    expect(stateView("parked")).toEqual({ word: "parked", tone: "plain" });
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

describe("the operation in words", () => {
  it("has spaces, and every hidden character written out", () => {
    expect(operationWords("update_context_item")).toBe("update context item");
    expect(operationWords("drop\u202e_table")).toBe("drop\\u202e table");
  });
});

describe("the newer of an answer and a read", () => {
  const of = (answer: string | undefined, read: string) =>
    newest(answer === undefined ? undefined : { state: answer }, { state: read }).state;
  it("is the answer while the read is older, and the read from then on", () => {
    expect(of(undefined, "open")).toBe("open");
    expect(of("approved", "open")).toBe("approved");
    expect(of("applied", "open")).toBe("applied");
    expect(of("applied", "applying")).toBe("applied");
    expect(of("failed", "approved")).toBe("failed");
    expect(of("approved", "applying")).toBe("applying");
    for (const end of ["applied", "failed", "expired"]) expect(of("approved", end)).toBe(end);
  });
});

describe("how a proposal ended", () => {
  const ME = { kind: "person", id: "usr_1" } as const;
  const other = { kind: "person", id: "usr_2", name: "Ravi\u202e" } as const;
  const text = (state: string, by?: typeof ME | typeof other) => {
    const e = endingOf(state, by, "usr_1");
    return e && [e.title, e.body];
  };
  it("is not said while it waits", () => expect(text("open")).toBeUndefined());
  it("names who answered", () => {
    expect(text("applied", ME)).toEqual(["The change was made", "You approved it."]);
    expect(text("applied", other)).toEqual(["The change was made", "Ravi\\u202e approved it."]);
    expect(text("applied")).toEqual(["The change was made", "Somebody approved it."]);
    expect(text("applying", ME)).toEqual(["The change is being made", "You approved it."]);
    expect(text("rejected", ME)).toEqual(["The change will not be made", "You declined it."]);
    expect(text("withdrawn")).toEqual(["The change will not be made", "The agent took it back."]);
  });
  it("without a reader that is known, an answer is nobody's own", () => {
    expect(endingOf("applied", undefined, undefined)?.body).toBe("Somebody approved it.");
  });
  it("says that the agent has to ask again when the change was not made", () => {
    for (const [state, by] of [
      ["failed", ME],
      ["failed", other],
      ["expired", ME],
      ["expired", undefined],
    ] as const) {
      expect(text(state, by)?.[0]).toBe("The change was not made");
      expect(text(state, by)?.[1]).toContain("The agent has to ask again.");
    }
    expect(text("expired")?.[1]).toContain("Nobody answered in time.");
    expect(text("expired", other)?.[1]).toContain("Ravi\\u202e approved it, but its time ran out first.");
  });
  it("is the server's own word for a state this console does not know", () =>
    expect(text("parked")).toEqual(["parked", undefined]));
});

describe("an answer that did not go through", () => {
  const error = (status: number) => new ApiError(status, { code: "x", message: "Why.", support_id: "s-1" });
  it("is said by what is known of it", () => {
    for (const status of [404, 409]) expect(refusal(error(status)).title).toBe("Your answer came too late");
    expect(refusal(error(403))).toEqual({ title: "You cannot answer this request", body: "Why." });
    expect(refusal(error(422))).toEqual({ title: "Your answer was not taken", body: "Why." });
    for (const e of [error(500), new TypeError("Failed to fetch")]) expect(refusal(e).title).toContain("not known");
  });
});
