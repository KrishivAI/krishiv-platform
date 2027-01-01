// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { beforeEach, describe, expect, it, vi } from "vitest";

const get = vi.hoisted(() => vi.fn());
const remember = vi.hoisted(() => vi.fn());
vi.mock("#lib/api/client.ts", () => ({ api: { GET: get }, body: (answer: { data: unknown }) => answer.data }));
vi.mock("#lib/prefs.ts", () => ({ rememberDashboardRuns: remember }));
import { followRuns } from "./follow";

describe("followRuns", () => {
  let reads: (object[] | Error)[] = [];
  const now = () => Promise.resolve();
  const asked = () => get.mock.calls.filter(([path]) => String(path).endsWith("/queries"));
  const kept = () => remember.mock.calls.flatMap(([ids]) => ids as string[]);
  beforeEach(() => {
    get.mockReset();
    remember.mockReset();
    get.mockImplementation((path: string) => {
      if (path === "/api/v1/me") return Promise.resolve({ data: { id: "usr_1" } });
      const read = reads.shift() ?? [];
      return read instanceof Error ? Promise.reject(read) : Promise.resolve({ data: { items: read } });
    });
  });

  it("reads the person's history until every statement has its query", async () => {
    const other = { id: "q_x", statement_id: "stmt_x" };
    reads = [
      [{ id: "q_1", statement_id: "stmt_1" }, other],
      [{ id: "q_2", statement_id: "stmt_2" }, other],
    ];
    await followRuns("w", ["stmt_1", "stmt_2"], now);
    expect(kept()).toEqual(["q_1", "q_2"]);
    expect(asked()).toHaveLength(2);
    expect(asked()[0]?.[1]).toMatchObject({ params: { path: { ws: "w" }, query: { person: "usr_1" } } });
  });
  it("tries again after a read that failed, and gives up after the third", async () => {
    reads = [new Error("offline"), [], [], [{ id: "q_1", statement_id: "stmt_1" }]];
    await followRuns("w", ["stmt_1"], now);
    expect(asked()).toHaveLength(3);
    expect(kept()).toEqual([]);
  });
  it("reads nothing when nothing ran", async () => {
    await followRuns("w", [], now);
    expect(get).not.toHaveBeenCalled();
  });
});
