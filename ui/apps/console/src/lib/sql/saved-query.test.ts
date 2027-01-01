// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import { personIs, sessionEnded } from "#lib/person.ts";
import { createSavedQuery, nameOfTitle, savedQueryIo, savedQueryName, savedQueryPath, titleOf } from "./saved-query.ts";

vi.mock("#lib/api/client.ts", async (original) => ({
  ...(await original<typeof import("#lib/api/client.ts")>()),
  api: { POST: vi.fn(), PATCH: vi.fn() },
  body: (r: { data: unknown }) => r.data,
}));

type Query = Parameters<typeof titleOf>[0];
const query = (name: string, version: number, document: Record<string, unknown>): Query =>
  ({ id: `id-${name}`, name, version, document }) as unknown as Query;
const taken = () =>
  new ApiError(409, { code: "conflict", class: "KRISHIV_OBJECT_NAME_TAKEN", message: "taken" } as never);

beforeEach(() => vi.resetAllMocks());

describe("a saved query's name", () => {
  it("comes from the title", () => {
    expect(nameOfTitle("Volume by symbol")).toBe("volume_by_symbol");
    expect(nameOfTitle("  Größe & Café! ")).toBe("gro_e_cafe");
    expect(nameOfTitle("2026 orders")).toBe("orders");
    expect(nameOfTitle("売上")).toBe("query");
    expect(nameOfTitle("売上", 2)).toBe("query_2");
  });

  it("stays within 64 characters with its number", () => {
    expect(nameOfTitle("a".repeat(80))).toHaveLength(64);
    expect(nameOfTitle("a".repeat(80), 12)).toBe(`${"a".repeat(61)}_12`);
  });

  it("is told apart from a file", () => {
    expect(savedQueryName(savedQueryPath("late_orders"))).toBe("late_orders");
    expect(savedQueryName("late_orders")).toBeUndefined();
    expect(savedQueryName("query:late orders.sql")).toBeUndefined();
    expect(savedQueryName("")).toBeUndefined();
  });
});

describe("saving", () => {
  it("takes the next free name when one is taken", async () => {
    const made = query("late_2", 1, { title: "Late" });
    vi.mocked(api.POST)
      .mockRejectedValueOnce(taken())
      .mockResolvedValueOnce({ data: made } as never);
    expect(await createSavedQuery("w", " Late ", "SELECT 1", new Map())).toBe(made);
    const sent = vi.mocked(api.POST).mock.calls.map((c) => (c[1] as unknown as { body: unknown }).body);
    const document = { version: 1, title: "Late", sql: "SELECT 1" };
    expect(sent).toEqual([
      { name: "late", document },
      { name: "late_2", document },
    ]);
  });

  it.each([
    ["another person signed in", () => (personIs({ id: "asha" }), personIs({ id: "ben" }))],
    ["the session ended", sessionEnded],
  ])("asks for no other name once %s", async (_, end) => {
    vi.mocked(api.POST).mockImplementationOnce(() => {
      end();
      return Promise.reject(taken());
    });
    await expect(createSavedQuery("w", "Late", "SELECT 1", new Map())).rejects.toMatchObject({ status: 409 });
    expect(api.POST).toHaveBeenCalledTimes(1);
  });

  it("asks before each name whether the copy is still wanted", async () => {
    vi.mocked(api.POST).mockRejectedValue(taken());
    const io = savedQueryIo("w", query("late", 3, { title: "Late" }));
    let left = 2;
    const mine = () => (left-- > 0 ? Promise.resolve() : Promise.reject(new Error("dropped")));
    await expect(io.write("query:late", "SELECT 2", undefined, mine)).rejects.toThrow("dropped");
    expect(api.POST).toHaveBeenCalledTimes(2);
  });

  it("does not try again after another refusal", async () => {
    vi.mocked(api.POST).mockRejectedValue(new ApiError(403, undefined));
    await expect(createSavedQuery("w", "Late", "SELECT 1", new Map())).rejects.toMatchObject({ status: 403 });
    expect(api.POST).toHaveBeenCalledTimes(1);
  });

  it("sends a create whose answer was lost again under the key it had, and every other one under its own", async () => {
    const made = { data: query("late_2", 1, { title: "Late" }) } as never;
    const post = vi.mocked(api.POST);
    const keys = new Map<string, string>();
    const save = (sql: string) => createSavedQuery("w", "Late", sql, keys);
    post.mockRejectedValueOnce(taken()).mockRejectedValueOnce(new TypeError("Failed to fetch"));
    await expect(save("SELECT 1")).rejects.toThrow("Failed to fetch");
    // "late" was deleted meanwhile: the retry still asks for the query that was perhaps made.
    post.mockResolvedValueOnce(made);
    await save("SELECT 1");
    // That Save is done: the same text saved once more is a new query.
    post.mockResolvedValueOnce(made);
    await save("SELECT 1");
    const sent = post.mock.calls.map((c) => {
      const init = c[1] as unknown as { headers: Record<string, string>; body: { name: string } };
      return [init.body.name, init.headers["Idempotency-Key"]];
    });
    expect(sent.map(([name]) => name)).toEqual(["late", "late_2", "late_2", "late"]);
    expect(sent[2]).toEqual(sent[1]);
    expect(new Set(sent.map(([, key]) => key)).size).toBe(3);
  });

  it("changes only the text, at the version it was read", async () => {
    const document = { version: 1, title: "Late", sql: "SELECT 1", compute: "etl", later_field: [1] };
    vi.mocked(api.PATCH).mockResolvedValue({ data: query("late", 5, { ...document, sql: "SELECT 2" }) } as never);
    const io = savedQueryIo("w", query("late", 4, document));
    expect(await io.write("query:late", "SELECT 2", "4")).toEqual({ path: "query:late", version_token: "5" });
    expect(vi.mocked(api.PATCH).mock.calls[0]?.[1]).toEqual({
      params: { path: { ws: "w", saved_query: "id-late" }, header: { "If-Match": '"4"' } },
      body: { document: { ...document, sql: "SELECT 2" } },
    });
  });

  it("saves a conflict's copy as a query of its own, and goes on with that one", async () => {
    const copy = query("late_copy", 1, { version: 1, title: "Late (copy)", sql: "SELECT 2" });
    vi.mocked(api.POST).mockResolvedValue({ data: copy } as never);
    vi.mocked(api.PATCH).mockResolvedValue({ data: { ...copy, version: 2 } } as never);
    const others = { version: 1, compute: "etl", description: "By hand", parameters: [{ name: "day" }], later: [1] };
    const heard: unknown[] = [];
    const io = savedQueryIo("w", query("late", 4, { ...others, title: "Late", sql: "SELECT 1" }), (q, isNew) =>
      heard.push([q.name, q.version, isNew]),
    );
    expect(await io.write("query:late (copy)", "SELECT 2", undefined)).toEqual({
      path: "query:late_copy",
      version_token: "1",
    });
    expect(vi.mocked(api.POST).mock.calls[0]?.[1]).toMatchObject({
      body: { name: "late_copy", document: { ...others, title: "Late (copy)", sql: "SELECT 2" } },
    });
    await io.write("query:late_copy", "SELECT 3", "1");
    expect(vi.mocked(api.PATCH).mock.calls[0]?.[1]).toMatchObject({
      params: { path: { saved_query: "id-late_copy" } },
    });
    expect(heard).toEqual([
      ["late_copy", 1, true],
      ["late_copy", 2, false],
    ]);
  });
});

it("lists a query without a title by its name", () => {
  expect(titleOf(query("late", 1, { title: "Late" }))).toBe("Late");
  expect(titleOf(query("late", 1, { title: " " }))).toBe("late");
});
