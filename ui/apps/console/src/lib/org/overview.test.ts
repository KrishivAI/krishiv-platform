// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { refreshedBy } from "#lib/frame-query.ts";
import { keys } from "#lib/query.ts";
import { type Attention, attentionText, editionWord, OVERVIEW_WATCH, overviewQuery } from "./overview";

describe("the organization's overview", () => {
  it("is what its watch reads again", () => {
    const read = OVERVIEW_WATCH.flatMap((t) => refreshedBy(t, keys.org())).map((f) => f.queryKey);
    expect(read).toEqual([overviewQuery().queryKey]);
  });

  it("says how many a line concerns", () => {
    expect(attentionText({ kind: "needs_reset", count: 1 }, undefined)).toMatch(/^1 active person has/);
    expect(attentionText({ kind: "needs_reset", count: 3 }, undefined)).toMatch(/^3 active people have/);
    expect(attentionText({ kind: "invitations_expired", count: 2 }, undefined)).toMatch(/^2 invitations ended/);
    expect(attentionText({ kind: "invitations_expiring", count: 1 }, undefined)).toMatch(/^1 invitation ends/);
    expect(attentionText({ kind: "single_administrator" }, undefined)).toMatch(/one administrator/);
  });

  it("says what the system's state is", () => {
    const line: Attention = { kind: "system" };
    expect(attentionText(line, { state: "attention" })).toMatch(/needs a look/);
    expect(attentionText(line, { state: "failing" })).toMatch(/does not work/);
    expect(attentionText(line, { state: "unavailable" })).toMatch(/could not be read/);
  });

  it("leaves out a kind it does not know, and shows an unknown edition as it is", () => {
    expect(attentionText({ kind: "new_kind" } as unknown as Attention, undefined)).toBeUndefined();
    expect(editionWord("open")).toBe("Open");
    expect(editionWord("other" as unknown as "open")).toBe("other");
  });
});
