// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import type { CatalogObject } from "#lib/catalog/queries.ts";
import { placesOf, walk, type Cursor, type Places, type Reader } from "./places.ts";

const vol = (id: string, full_name = `main.raw.${id}`) => ({ id, full_name, kind: "volume" }) as CatalogObject;
type Level = Record<string, { items: string[]; next?: string }>;
/** A server of `cats`, whose lists are keyed `id` or `id@token`. */
const server = (cats: { id: string; kind: string }[], schemas: Level, volumes: Level) => {
  const at = (level: Level, id: string, token?: string) => {
    const page = level[token === undefined ? id : `${id}@${token}`];
    if (!page) throw new ApiError(404, undefined);
    return page;
  };
  return {
    catalogs: vi.fn<Reader["catalogs"]>(async () => ({ items: cats })),
    schemas: vi.fn<Reader["schemas"]>(async (id, token) => {
      const { items, next } = at(schemas, id, token);
      return { items: items.map((s) => ({ id: s })), next_page_token: next };
    }),
    volumes: vi.fn<Reader["volumes"]>(async (id, token) => {
      const { items, next } = at(volumes, id, token);
      return { items: items.map((v) => vol(v)), next_page_token: next ?? null };
    }),
  };
};
const ids = (p: Places) => p.volumes.map((v) => v.id);
const MANAGED = [{ id: "c1", kind: "managed" }];

describe("walk", () => {
  it("reads every page of every level, and asks nothing of an external database", async () => {
    const read = server(
      [...MANAGED, { id: "pg", kind: "foreign" }, { id: "c2", kind: "managed" }],
      { c1: { items: ["s1"], next: "t" }, "c1@t": { items: ["s2"] }, c2: { items: ["s3"] } },
      { s1: { items: ["a"], next: "u" }, "s1@u": { items: ["b"] }, s2: { items: [] }, s3: { items: ["c"] } },
    );
    const all = await walk(read);
    expect(ids(all)).toEqual(["a", "b", "c"]);
    expect(all.next).toBeUndefined();
    expect(read.schemas.mock.calls.map(([id]) => id)).not.toContain("pg");
  });

  it("stops at its bound and goes on from there, missing nothing and reading nothing twice", async () => {
    const many = Array.from({ length: 23 }, (_, i) => `s${i}`);
    const read = server(
      MANAGED,
      { c1: { items: many } },
      Object.fromEntries(many.map((s) => [s, { items: [`v-${s}`] }])),
    );
    const found: string[] = [];
    let cursor: Cursor | undefined;
    let pages = 0;
    do {
      const calls = () =>
        read.catalogs.mock.calls.length + read.schemas.mock.calls.length + read.volumes.mock.calls.length;
      const before = calls();
      const page: Places = await walk(read, cursor, 7);
      expect(calls() - before).toBeLessThanOrEqual(7);
      found.push(...ids(page));
      cursor = page.next;
      pages += 1;
    } while (cursor);
    expect(found).toEqual(many.map((s) => `v-${s}`));
    expect(read.volumes).toHaveBeenCalledTimes(23);
    expect(pages).toBe(4);
  });

  it("ends without one more page when the bound falls on the last request", async () => {
    const read = server(MANAGED, { c1: { items: ["s1"] } }, { s1: { items: ["a"] } });
    expect((await walk(read, undefined, 3)).next).toBeUndefined();
  });

  it("skips a schema or catalog that is gone, and fails on anything else", async () => {
    const read = server(
      [...MANAGED, { id: "gone", kind: "managed" }],
      { c1: { items: ["no", "s1"] } },
      { s1: { items: ["a"] } },
    );
    expect(ids(await walk(read))).toEqual(["a"]);
    read.volumes.mockRejectedValue(new ApiError(503, undefined));
    await expect(walk(read)).rejects.toThrow("503");
  });

  it("does not change the cursor it was given (a retry starts from the same place)", async () => {
    const read = server(MANAGED, { c1: { items: ["s1", "s2"] } }, { s1: { items: ["a"] }, s2: { items: ["b"] } });
    const { next } = await walk(read, undefined, 2);
    const before = structuredClone(next);
    expect(ids(await walk(read, next))).toEqual(["a", "b"]);
    expect(next).toEqual(before);
  });
});

it("shows each volume once, by full name", () => {
  const [a, b] = [vol("1", "main.raw.z"), vol("2", "main.ops.a")];
  expect(placesOf([{ volumes: [a] }, { volumes: [b, a] }]).map((v) => v.full_name)).toEqual([
    "main.ops.a",
    "main.raw.z",
  ]);
});

it("puts the person's own volume first, once, and calls no other volume theirs", () => {
  const own = { id: "me", full_name: "users.asha.files" };
  const walked = [vol("1", "main.raw.z"), vol("ben", "users.ben.files"), vol("me", "users.asha.files")];
  const found = [
    { ...own, mine: true },
    { id: "1", full_name: "main.raw.z", mine: false },
    { id: "ben", full_name: "users.ben.files", mine: false },
  ];
  expect(placesOf([{ volumes: walked }], own)).toEqual(found);
  expect(placesOf([], own)).toEqual(found.slice(0, 1));
});
