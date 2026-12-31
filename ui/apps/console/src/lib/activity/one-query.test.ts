// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import type { QueryRecord } from "#lib/queries/record.ts";
import { keyParts, readOne } from "./one-query.ts";

const A = "11111111-1111-7111-8111-111111111111";
const B = "22222222-2222-7222-8222-222222222222";
const record = (compute: string, more: Partial<QueryRecord> = {}) =>
  ({ id: `${compute}/s/q1`, query_id: "q1", compute_id: compute, phase: "history", ...more }) as QueryRecord;
const answer = (data: unknown) => ({ data, response: new Response() }) as never;

/** The server: what it answers to the engine's id, and its list page by page. */
function server(one: QueryRecord | undefined, pages: QueryRecord[][] = []) {
  return vi.spyOn(api, "GET").mockImplementation(((
    path: string,
    init: { params: { query?: { page_token?: string } } },
  ) => {
    if (path.endsWith("{query_id}")) {
      return one ? Promise.resolve(answer(one)) : Promise.reject(new ApiError(404, undefined));
    }
    const at = Number(init.params.query?.page_token ?? 0);
    const next = at + 1 < pages.length ? { next_page_token: String(at + 1) } : {};
    return Promise.resolve(answer({ items: pages[at] ?? [], ...next }));
  }) as never);
}

afterEach(() => vi.restoreAllMocks());

describe("keyParts", () => {
  it("takes a key apart, and knows an id alone from it", () => {
    expect(keyParts("cmp/s-1/q1")).toEqual({ compute: "cmp", session: "s-1", id: "q1" });
    expect(keyParts("cmp/a%2Fb%25/q1")).toEqual({ compute: "cmp", session: "a/b%", id: "q1" });
    expect(keyParts("q1")).toBeUndefined();
  });
});

describe("readOne", () => {
  it("takes the server's answer to the id when it is this query", async () => {
    const get = server(record(A));
    expect(await readOne("acme", `${A}/s/q1`)).toEqual({ record: record(A), byId: true });
    expect(get).toHaveBeenCalledTimes(1);
  });
  it("never shows another compute's query of the same id: it is looked for in the list, page by page", async () => {
    server(record(A), [[record(A)], [record(B)]]);
    expect(await readOne("acme", `${B}/s/q1`)).toEqual({ record: record(B), byId: false });
  });
  it("keeps the list's record of a query that ended, and reads one that runs again", async () => {
    const get = server(undefined, [[record(B, { state: "finished" })]]);
    const ended = record(B, { state: "failed" });
    expect(await readOne("acme", ended.id, ended)).toEqual({ record: ended, byId: false });
    expect(get).toHaveBeenCalledTimes(1);
    const runs = record(B, { state: "running", phase: "live" });
    expect((await readOne("acme", runs.id, runs)).record.state).toBe("finished");
  });
  it("says that it is gone when no list has it, and passes another failure on", async () => {
    server(record(A), [[record(A)]]);
    await expect(readOne("acme", `${B}/s/q1`)).rejects.toMatchObject({ status: 404 });
    vi.spyOn(api, "GET").mockRejectedValue(new ApiError(503, undefined));
    await expect(readOne("acme", `${B}/s/q1`)).rejects.toMatchObject({ status: 503 });
  });
});
