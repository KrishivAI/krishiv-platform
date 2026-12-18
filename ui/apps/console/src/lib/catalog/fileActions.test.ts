// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import {
  baseName,
  bringBack,
  deleteFile,
  fileChanged,
  moveFile,
  moveTarget,
  NothingHeld,
  refusal,
  restoreVersion,
  undoDelete,
  type DeletedFile,
} from "./fileActions.ts";
import type { FileEntry } from "./files.ts";

const V1 = "00000000-0000-0000-0000-000000000001";
const V2 = "00000000-0000-0000-0000-000000000002";
const V3 = "00000000-0000-0000-0000-000000000003";
const file: FileEntry = {
  path: "raw/a.csv",
  file_id: "fil_1",
  size: 1,
  version: V2,
  modified_at: "2026-12-12T08:00:00Z",
};
const gone = (file_id: string, version: string, held: string[] = [V1]): DeletedFile => ({
  file_id,
  version,
  deleted_at: "2026-12-12T09:00:00Z",
  versions: held.map((v) => ({ version: v, kind: "save", committed_at: "2026-12-12T08:00:00Z" })),
  more_versions: false,
});
const answers = (data: unknown) => ({ data, response: new Response() }) as never;

afterEach(() => vi.restoreAllMocks());

describe("where a file or folder goes", () => {
  it("names the last part of a path", () => {
    expect(baseName("raw/a.csv")).toBe("a.csv");
    expect(baseName("raw/2026/")).toBe("2026");
    expect(baseName("a.csv")).toBe("a.csv");
  });
  it.each([
    ["raw/a.csv", "raw/b.csv", "raw/b.csv"],
    ["raw/a.csv", "/b.csv", "b.csv"],
    ["raw/a.csv", "done/", "done/a.csv"],
    ["raw/a.csv", "/", "a.csv"],
    ["raw/a.csv", " raw/b.csv ", "raw/b.csv"],
    ["raw/2026/", " old/ ", "old/"],
    ["raw/2026/", "old/2026", "old/2026/"],
    ["raw/2026/", "old/2026/", "old/2026/"],
  ])("%s typed to %s goes to %s", (from, typed, to) => {
    expect(moveTarget(from, typed)).toBe(to);
  });
  it.each([
    ["raw/a.csv", ""],
    ["raw/a.csv", "raw/a.csv"],
    ["raw/a.csv", "raw/"],
    ["raw/a.csv", " raw/a.csv "],
    ["raw/a.csv", "  "],
    ["raw/2026/", "raw/2026"],
    ["raw/2026/", "/"],
  ])("%s typed to %s goes nowhere", (from, typed) => {
    expect(moveTarget(from, typed)).toBeUndefined();
  });
});

describe("changes name the version the person saw", () => {
  it("a file's move has it, a folder's has none", async () => {
    const post = vi.spyOn(api, "POST").mockResolvedValue(answers({ moved: 1 }));
    await moveFile("ws", "vol", "raw/a.csv", "b.csv", V2);
    await moveFile("ws", "vol", "raw/", "old/");
    expect(post.mock.calls.map((c) => (c[1] as { body: unknown }).body)).toEqual([
      { to: "b.csv", if_version: V2 },
      { to: "old/" },
    ]);
  });
  it("a delete and a restore have it", async () => {
    const del = vi.spyOn(api, "DELETE").mockResolvedValue(answers({ file_id: "fil_1", version: V3 }));
    const post = vi.spyOn(api, "POST").mockResolvedValue(answers(file));
    await deleteFile("ws", "vol", file);
    await restoreVersion("ws", "vol", file, V1);
    expect(del.mock.calls[0]?.[1]).toMatchObject({
      params: { path: { path: "raw/a.csv" }, query: { if_version: V2 } },
    });
    expect(post.mock.calls[0]?.[1]).toMatchObject({ body: { version: V1, if_version: V2 } });
  });
});

describe("a deleted file comes back", () => {
  it("with its newest version held, by its id", async () => {
    const post = vi.spyOn(api, "POST").mockResolvedValue(answers(file));
    await bringBack("ws", "vol", "raw/a.csv", gone("fil_1", V3, [V2, V1]));
    expect(post.mock.calls[0]?.[1]).toMatchObject({ body: { version: V2, if_version: V3, file_id: "fil_1" } });
  });
  it("not when no version is held: nothing is asked of the server", async () => {
    const post = vi.spyOn(api, "POST");
    await expect(bringBack("ws", "vol", "raw/a.csv", gone("fil_1", V3, []))).rejects.toBeInstanceOf(NothingHeld);
    expect(post).not.toHaveBeenCalled();
  });
  it("an undo takes the delete it answers, past other files deleted at the path since", async () => {
    const get = vi
      .spyOn(api, "GET")
      .mockResolvedValueOnce(answers({ versions: [], deleted: [gone("fil_9", V3)], next_page_token: "p2" }))
      .mockResolvedValueOnce(answers({ versions: [], deleted: [gone("fil_1", V2), gone("fil_1", V3, [V2])] }));
    const post = vi.spyOn(api, "POST").mockResolvedValue(answers(file));
    await undoDelete("ws", "vol", "raw/a.csv", { file_id: "fil_1", version: V3 });
    expect(get.mock.calls.map((c) => (c[1] as { params: { query: unknown } }).params.query)).toEqual([
      { deleted: "true", page_token: undefined },
      { deleted: "true", page_token: "p2" },
    ]);
    expect(post.mock.calls[0]?.[1]).toMatchObject({ body: { version: V2, if_version: V3, file_id: "fil_1" } });
  });
  it("an undo of a delete the server no longer lists says nothing is held", async () => {
    vi.spyOn(api, "GET").mockResolvedValue(answers({ versions: [], deleted: [] }));
    await expect(undoDelete("ws", "vol", "a", { file_id: "fil_1", version: V3 })).rejects.toBeInstanceOf(NothingHeld);
  });
});

describe("a refusal", () => {
  it("is a changed file only for a 409 that names it, as its class or its code", () => {
    const of = (status: number, body: object) => new ApiError(status, { message: "m", ...body } as never);
    expect(fileChanged(of(409, { code: "conflict", class: "KRISHIV_FILE_CHANGED" }))).toBe(true);
    expect(fileChanged(of(409, { code: "KRISHIV_FILE_CHANGED" }))).toBe(true);
    expect(fileChanged(of(409, { code: "conflict", class: "KRISHIV_FILE_EXISTS" }))).toBe(false);
    expect(fileChanged(of(503, { code: "unavailable" }))).toBe(false);
    expect(fileChanged(new TypeError("no network"))).toBe(false);
  });
  it("is the server's sentence with its hint", () => {
    const error = { code: "CONFLICT", message: "The file changed.", support_id: "s" };
    expect(refusal(new ApiError(409, { ...error, hint: "Read it again." } as never))).toBe(
      "The file changed. Read it again.",
    );
    expect(refusal(new ApiError(409, error as never))).toBe("The file changed.");
    expect(refusal(new Error("no network"))).toBe("no network");
  });
});
