// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "#lib/api/client.ts";
import {
  copiesAgain,
  eventText,
  holdsTheLog,
  listedBy,
  reasonProblem,
  roughTime,
  stoppedIn,
  stoppedQuery,
  streamErrorText,
  streamHref,
  streamsQuery,
  streamStateText,
  streamStateTone,
  type Stream,
} from "./streams.ts";

const stream = (id: string, extra: Partial<Stream> = {}): Stream => ({
  id,
  pipeline_id: "pl_orders",
  connection_id: "con_shop",
  source_object: `public.${id}`,
  target_table: `main.sales.${id}`,
  mode: "snapshot_then_changes",
  state: "streaming",
  rows_copied: 10,
  updated_at: "2026-11-28T16:00:00Z",
  ...extra,
});

describe("the words of a stream", () => {
  it("show what this console does not know as it is", () => {
    expect(streamStateText("streaming")).toBe("Live");
    expect(streamStateText("toString")).toBe("toString");
    expect(streamStateTone("resting")).toBe("plain");
    expect(eventText({ seq: 1, at: "", kind: "moved" })).toBe("moved");
    expect(eventText({ seq: 1, at: "", kind: "state", after: "resting" })).toBe("Now: resting");
    expect(streamErrorText("KRISHIV_CDC_SLOT_LOST")).toMatch(/Copy the table again/);
    expect(streamErrorText("KRISHIV_NEW")).toBe("The engine stopped on this table.");
  });

  it("give a time in its largest whole unit", () => {
    expect([0, 59.9, 60, 3_599, 3_600, 172_799, 172_800].map((s) => roughTime(s, "en"))).toEqual([
      "0 seconds",
      "59 seconds",
      "1 minute",
      "59 minutes",
      "1 hour",
      "47 hours",
      "2 days",
    ]);
  });
});

describe("the table that holds the log", () => {
  const stuck = stream("orders", { state: "failed", lag_bytes: 5_000 });

  it("is the one in trouble that is furthest behind", () => {
    const less = stream("items", { state: "degraded", lag_bytes: 100 });
    const busy = stream("users", { lag_bytes: 9_000 });
    expect(holdsTheLog([less, busy, stuck])?.id).toBe("orders");
  });

  it("is none when no other table reads through its connection, or its slot is lost", () => {
    expect(holdsTheLog([stuck, stream("users", { connection_id: "con_b" })])).toBeUndefined();
    const lost = { ...stuck, last_error: { class: "KRISHIV_CDC_SLOT_LOST" } };
    expect(holdsTheLog([lost, stream("users")])).toBeUndefined();
  });
});

it("copies a table again only when there is a copy and none is under way", () => {
  expect(copiesAgain(stream("a", { state: "failed" }))).toBe(true);
  expect(copiesAgain(stream("a", { mode: "changes" }))).toBe(false);
  expect(copiesAgain(stream("a", { pending_resync_id: "rsr_1" }))).toBe(false);
  expect(copiesAgain(stream("a", { state: "removed" }))).toBe(false);
});

it("counts the characters of a trimmed reason as the server does", () => {
  expect(reasonProblem(" \n ")).toBeDefined();
  expect(reasonProblem(` ${"😀".repeat(500)} `)).toBeUndefined();
  expect(reasonProblem("é".repeat(501))).toBeDefined();
});

it("opens one table in place of what another tab had open", () => {
  const url = { pathname: "/w/acme/pipelines/pl_orders", search: "?tab=graph&dataset=main.a.b&version=2" };
  expect(streamHref(url, "ist_1")).toBe("/w/acme/pipelines/pl_orders?tab=streams&stream=ist_1");
});

it("is read more often while a table moves", () => {
  const every = (state: string) =>
    streamsQuery("acme", "pl").refetchInterval({ state: { data: { pages: [{ items: [stream("a", { state })] }] } } });
  expect(every("resyncing")).toBe(5_000);
  expect(every("streaming")).toBe(30_000);
  expect(streamsQuery("acme", "pl", true).refetchInterval({ state: { data: { pages: [] } } })).toBe(false);
});

describe("what the server is asked for", () => {
  afterEach(() => vi.restoreAllMocks());

  it("is every stopped table of the pipeline, however many pages they are on", async () => {
    const answers = [
      { items: [stream("a", { state: "failed" })], next_page_token: "t2" },
      { items: [], next_page_token: "t3" },
      { items: [stream("z", { state: "failed" })] },
    ];
    const get = vi
      .spyOn(api, "GET")
      .mockImplementation((() => Promise.resolve({ data: answers.shift(), response: new Response() })) as never);
    expect((await stoppedQuery("acme", "pl_1").queryFn()).map((s) => s.id)).toEqual(["a", "z"]);
    const asked = get.mock.calls.map((c) => (c[1] as { params: { query: object } }).params.query);
    expect(asked).toMatchObject([
      { pipeline_id: "pl_1", state: "failed" },
      { page_token: "t2", state: "failed" },
      { page_token: "t3", state: "failed" },
    ]);
  });

  it("keeps the stopped tables it found when a later page fails, and fails when it found none", async () => {
    const answers = [
      () => Promise.resolve({ items: [stream("a", { state: "failed" })], next_page_token: "t2" }),
      () => Promise.reject(new Error("offline")),
      () => Promise.reject(new Error("offline")),
    ];
    vi.spyOn(api, "GET").mockImplementation((async () => ({
      data: await answers.shift()?.(),
      response: new Response(),
    })) as never);
    expect((await stoppedQuery("acme", "pl_1").queryFn()).map((s) => s.id)).toEqual(["a"]);
    await expect(stoppedQuery("acme", "pl_1").queryFn()).rejects.toThrow("offline");
  });

  it("is joined with the stopped tables of the list, each once", () => {
    const [a, b, c] = ["a", "b", "c"].map((id) => stream(id, { state: "failed" })) as [Stream, Stream, Stream];
    const ids = (found: Stream[]) => found.map((s) => s.id);
    expect(ids(stoppedIn([a, stream("live"), b], [b, c]))).toEqual(["a", "b", "c"]);
    expect(ids(stoppedIn([stream("live"), a]))).toEqual(["a"]);
    expect(stoppedIn([stream("live")])).toEqual([]);
  });

  it("goes by the id of the pipeline that was read, never by its address", () => {
    expect(listedBy({ id: "pl_1" })).toBe("pl_1");
    expect(listedBy({ id: "pl_1", deleted_at: "2027-01-01T00:00:00Z" })).toBeUndefined();
    expect(listedBy(undefined)).toBeUndefined();
  });
});
