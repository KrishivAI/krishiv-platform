// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "#lib/api/client.ts";
import { certificationsQuery, idIn, markOf } from "./certification.ts";

afterEach(() => vi.restoreAllMocks());

describe("markOf", () => {
  it("tells a certified object from one that changed after it, and from a deprecated one", () => {
    expect(markOf({ status: "certified" })).toBe("certified");
    expect(markOf({ status: "certified", changed_since: "2026-12-01T00:00:00Z" })).toBe("changed");
    expect(markOf({ status: "deprecated", changed_since: "2026-12-01T00:00:00Z" })).toBe("deprecated");
  });
  it("says nothing without a certification, or for a state it does not know", () => {
    expect(markOf(undefined)).toBeUndefined();
    expect(markOf({ status: "reviewed" as "certified" })).toBeUndefined();
  });
});

describe("certificationsQuery", () => {
  it("reads every page", async () => {
    const pages = [{ items: [{ id: "tbl_a" }], next_page_token: "p2" }, { items: [{ id: "tbl_b" }] }];
    const tokens: unknown[] = [];
    vi.spyOn(api, "GET").mockImplementation((async (
      _: string,
      init: { params: { query: { page_token?: string } } },
    ) => {
      tokens.push(init.params.query.page_token);
      return { data: pages[tokens.length - 1], response: new Response(null, { status: 200 }) };
    }) as never);
    const all = await certificationsQuery("ws_1").queryFn();
    expect(all.map((c) => c.id)).toEqual(["tbl_a", "tbl_b"]);
    expect(tokens).toEqual([undefined, "p2"]);
  });
});

it("idIn takes the id from kind and id", () => expect(idIn("table/tbl_a")).toBe("tbl_a"));
