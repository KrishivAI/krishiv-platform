// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import type { QueryRecord } from "#lib/queries/record.ts";
import { keyParts, readOne } from "./one-query.ts";

const A = "11111111-1111-7111-8111-111111111111";
const B = "22222222-2222-7222-8222-222222222222";
const record = (compute: string, more: Partial<QueryRecord> = {}) =>
  ({
    id: `${compute}/s/q1`,
    query_id: "q1",
    compute_id: compute,
    session_id: "s",
    phase: "history",
    ...more,
  }) as QueryRecord;
const answer = (data: unknown) => ({ data, response: new Response() }) as never;

/** The server's queries: the parameters it is given narrow them. */
const server = (...held: QueryRecord[]) =>
  vi.spyOn(api, "GET").mockImplementation(((
    _: string,
    { params }: { params: { path: { query_id: string }; query: { compute?: string; session?: string } } },
  ) => {
    const { compute, session } = params.query;
    const one = held.find(
      (r) =>
        r.query_id === params.path.query_id &&
        (!compute || r.compute_id === compute) &&
        (!session || r.session_id === session),
    );
    return one ? Promise.resolve(answer(one)) : Promise.reject(new ApiError(404, undefined));
  }) as never);

afterEach(() => vi.restoreAllMocks());

describe("keyParts", () => {
  it("takes a key apart, and knows an id alone from it", () => {
    expect(keyParts("cmp/s-1/q1")).toEqual({ compute: "cmp", session: "s-1", id: "q1" });
    expect(keyParts("cmp/a%2Fb%25/q1")).toEqual({ compute: "cmp", session: "a/b%", id: "q1" });
    expect(keyParts("q1")).toBeUndefined();
  });
});

describe("readOne", () => {
  it("reads the query of this compute and session, whatever else has its id", async () => {
    const get = server(record(A), record(B));
    expect(await readOne("acme", `${B}/s/q1`)).toEqual(record(B));
    expect(get).toHaveBeenCalledTimes(1);
  });
  it("takes an id alone as the server does", async () => {
    server(record(A), record(B));
    expect(await readOne("acme", "q1")).toEqual(record(A));
  });
  it("says that it is gone when the server does, or answers another query", async () => {
    server(record(A));
    await expect(readOne("acme", `${B}/s/q1`)).rejects.toMatchObject({ status: 404 });
    vi.spyOn(api, "GET").mockResolvedValue(answer(record(A)));
    await expect(readOne("acme", `${B}/s/q1`)).rejects.toMatchObject({ status: 404 });
  });
  it("passes another failure on", async () => {
    vi.spyOn(api, "GET").mockRejectedValue(new ApiError(503, undefined));
    await expect(readOne("acme", `${B}/s/q1`)).rejects.toMatchObject({ status: 503 });
  });
});
