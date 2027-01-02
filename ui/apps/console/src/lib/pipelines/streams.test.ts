// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import { makeQueryClient } from "#lib/frame-query.ts";
import {
  allKnown,
  copiesAgain,
  eventText,
  holdsTheLog,
  listAnswers,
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
    const answer = await stoppedQuery("acme", "pl_1").queryFn();
    expect(stoppedIn(...answer).map((s) => s.id)).toEqual(["a", "z"]);
    expect(answer.some((a) => a.complete)).toBe(true);
    const asked = get.mock.calls.map((c) => (c[1] as { params: { query: object } }).params.query);
    expect(asked).toMatchObject([
      { pipeline_id: "pl_1", state: "failed" },
      { page_token: "t2", state: "failed" },
      { page_token: "t3", state: "failed" },
    ]);
  });

  it("counts each page of that search from when it was asked for", async () => {
    const [a, z] = [stream("a", { state: "failed" }), stream("z", { state: "failed" })];
    const answers = [{ items: [a], next_page_token: "t2" }, { items: [z] }];
    let now = 10;
    vi.spyOn(Date, "now").mockImplementation(() => now);
    vi.spyOn(api, "GET").mockImplementation((() => {
      now += 10;
      return Promise.resolve({ data: answers.shift(), response: new Response() });
    }) as never);
    const search = await stoppedQuery("acme", "pl_1").queryFn();
    // Between the two pages the list had both as running: only "z" stopped after that.
    const list = listAnswers([{ items: [stream("a"), stream("z")], at: 15 }]);
    expect(stoppedIn(...list, ...search).map((s) => s.id)).toEqual(["z"]);
    expect(allKnown(list, false, search, false)).toBe(true);
  });

  /** A first page with one stopped table, then `error` for whatever is asked next. */
  const firstPageThen = (error: Error) => {
    const answers = [{ items: [stream("a", { state: "failed" })], next_page_token: "t2" }];
    vi.spyOn(api, "GET").mockImplementation((() => {
      const data = answers.shift();
      return data ? Promise.resolve({ data, response: new Response() }) : Promise.reject(error);
    }) as never);
  };

  it.each([
    ["no connection", new Error("offline")],
    ["a server in trouble", new ApiError(503, undefined)],
    ["too many questions", new ApiError(429, undefined)],
  ])(
    "keeps the stopped tables it found when a later page fails (%s), and says they may not be all",
    async (_, error) => {
      firstPageThen(error);
      const answer = await stoppedQuery("acme", "pl_1").queryFn();
      expect(stoppedIn(...answer).map((s) => s.id)).toEqual(["a"]);
      expect(answer.some((a) => a.complete)).toBe(false);
      await expect(stoppedQuery("acme", "pl_1").queryFn()).rejects.toBe(error);
    },
  );

  it.each([
    ["the session ended", new ApiError(401, undefined)],
    [
      "the second factor is asked for",
      new ApiError(403, {
        code: "permission_denied",
        class: "KRISHIV_SECOND_FACTOR_REQUIRED",
        message: "Confirm it is you.",
        details: {},
        support_id: "stub-mfa",
      } as unknown as ConstructorParameters<typeof ApiError>[1]),
    ],
  ])("passes on a refusal on page two: %s", async (_, error) => {
    const [onUnauthenticated, onSecondFactor] = [vi.fn(), vi.fn()];
    const client = makeQueryClient(onUnauthenticated, onSecondFactor);
    firstPageThen(error);
    const { queryKey, queryFn } = stoppedQuery("acme", "pl_1");
    await expect(client.fetchQuery({ queryKey, queryFn })).rejects.toBe(error);
    expect(onUnauthenticated).toHaveBeenCalledTimes(error.status === 401 ? 1 : 0);
    expect(onSecondFactor).toHaveBeenCalledTimes(error.status === 403 ? 1 : 0);
  });

  describe("the stopped tables of two answers", () => {
    const bad = (id: string) => stream(id, { state: "failed" });
    const ids = (found: Stream[]) => found.map((s) => s.id);

    it("are those of the newest complete answer alone, whichever that is", () => {
      const old = { streams: [bad("a")], complete: true, at: 1 };
      const now = { streams: [], complete: true, at: 2 };
      expect(stoppedIn(old, now)).toEqual([]);
      expect(stoppedIn(now, old)).toEqual([]);
      expect(ids(stoppedIn({ ...old, complete: false }, { ...now, streams: [bad("b")] }))).toEqual(["b"]);
    });

    it("gain what a newer incomplete answer adds, and lose what it says runs again", () => {
      const old = { streams: [bad("a"), bad("b")], complete: true, at: 1 };
      expect(ids(stoppedIn(old, { streams: [stream("a"), bad("c")], complete: false, at: 2 }))).toEqual(["b", "c"]);
    });

    it("are joined when neither is complete, each once, the newer one first believed", () => {
      const list = { streams: [bad("a"), stream("b"), bad("c")], complete: false, at: 2 };
      const asked = { streams: [bad("a"), bad("b"), bad("d")], complete: false, at: 1 };
      expect(ids(stoppedIn(list, asked)).toSorted()).toEqual(["a", "c", "d"]);
      expect(ids(stoppedIn(list, undefined))).toEqual(["a", "c"]);
      expect(stoppedIn(undefined, undefined)).toEqual([]);
    });

    it("take each page of the list from when it was read, and clear from when the oldest was", () => {
      const first = { items: [bad("a")], next_page_token: "t2", at: 1 };
      const second = { items: [bad("b")], at: 3 };
      const none = { streams: [], complete: true, at: 2 };
      expect(ids(stoppedIn(...listAnswers([first]), none))).toEqual([]);
      expect(ids(stoppedIn(...listAnswers([first, second]), none))).toEqual(["b"]);
      const before = { streams: [bad("c")], complete: true, at: 0 };
      expect(ids(stoppedIn(...listAnswers([first]), before))).toEqual(["c", "a"]);
      expect(ids(stoppedIn(...listAnswers([first, second]), before))).toEqual(["a", "b"]);
      expect(listAnswers(undefined)).toEqual([]);
    });

    it("are all known by a complete answer, but not by a list older than a search that broke off", () => {
      const list = listAnswers([{ items: [bad("a")], at: 2 }]);
      const part = (at: number) => [{ streams: [bad("a"), bad("b")], complete: false, at }];
      const full = [{ streams: [], complete: true, at: 3 }, ...part(3)];
      expect(allKnown(list, false, part(3), false)).toBe(false);
      expect(allKnown(list, false, part(2), false)).toBe(false);
      expect(allKnown(list, false, part(1), false)).toBe(true);
      expect(allKnown(list, false, [...part(1), ...part(3)], false)).toBe(false);
      expect(allKnown(list, false, undefined, true)).toBe(true);
      expect(allKnown(list, true, part(1), false)).toBe(false);
      expect(allKnown([], false, full, false)).toBe(true);
      expect(allKnown([], false, full, true)).toBe(false);
    });
  });

  it("goes by the id of the pipeline that was read, never by its address", () => {
    expect(listedBy({ id: "pl_1" })).toBe("pl_1");
    expect(listedBy({ id: "pl_1", deleted_at: "2027-01-01T00:00:00Z" })).toBeUndefined();
    expect(listedBy(undefined)).toBeUndefined();
  });
});
