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
  moveFolder,
  MoveStopped,
  moveTarget,
  NothingHeld,
  pathProblem,
  pathTaken,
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
  versions: held.map((v) => ({ version: v, kind: "save", current: false, committed_at: "2026-12-12T08:00:00Z" })),
  more_versions: false,
});
const answers = (data: unknown) => ({ data, response: new Response() }) as never;

const refused = (name: string) =>
  new ApiError(409, { code: "conflict", class: name, message: name, support_id: "s" } as never);

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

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

describe("a path the server would refuse", () => {
  it.each([
    ["a//b", "empty"],
    ["a//", "empty"],
    ["a/../b", "dots"],
    ["./a", "dots"],
    ["a\\b", "characters"],
    ["a\tb", "characters"],
    [".versions/a", "reserved"],
    [".staging/", "reserved"],
    ["é".repeat(257), "long"],
  ])("%j is said to be %s", (to, problem) => {
    expect(pathProblem(to)).toBe(problem);
  });
  it.each(["a.csv", "a/b/", "a/.versions/b", ".versionsx", "...", "é".repeat(256), "a".repeat(512) + "/"])(
    "%j is fine",
    (to) => {
      expect(pathProblem(to)).toBeUndefined();
    },
  );
});

describe("a folder of more than 1,000 files", () => {
  const BIG = "KRISHIV_FOLDER_TOO_LARGE_TO_MOVE";
  /** A volume of files that moves at most `most` of them at once, as the server does. */
  function volume(paths: string[], most: number) {
    const files = new Map(paths.map((path, i) => [path, { ...file, path, version: `v${i}` }]));
    const sent: { path: string; to: string; if_version?: string }[] = [];
    vi.spyOn(api, "GET").mockImplementation(((_: string, o: { params: { query: Record<string, string> } }) => {
      const { prefix = "", page_token: at = "0" } = o.params.query;
      const under = [...files.values()].filter((f) => f.path.startsWith(prefix));
      const here = under.filter((f) => !f.path.slice(prefix.length).includes("/"));
      const rest = under.filter((f) => !here.includes(f)).map((f) => f.path.slice(prefix.length).split("/")[0]);
      const all = [...new Set(rest)].map((name) => `${prefix}${name}/`);
      const next = Number(at) + 2;
      return Promise.resolve(
        answers({
          files: here.slice(Number(at), next),
          folders: at === "0" ? all : [],
          next_page_token: next < here.length ? String(next) : undefined,
        }),
      );
    }) as never);
    vi.spyOn(api, "POST").mockImplementation(((
      _: string,
      o: { params: { path: { path: string } }; body: { to: string; if_version?: string } },
    ) => {
      const { path } = o.params.path;
      sent.push({ path, ...o.body });
      const moving = [...files.keys()].filter((p) => (path.endsWith("/") ? p.startsWith(path) : p === path));
      if (moving.length > most) return Promise.reject(refused(BIG));
      for (const p of moving) {
        const f = files.get(p);
        files.delete(p);
        const to = o.body.to + p.slice(path.length);
        if (f) files.set(to, { ...f, path: to });
      }
      return Promise.resolve(answers({ moved: moving.length }));
    }) as never);
    return { sent, paths: () => [...files.keys()].sort() };
  }

  it("goes as its own files at their versions, then its sub-folders without one", async () => {
    const v = volume(["in/1", "in/2", "in/3", "in/a/1", "in/a/2", "in/b/1", "in/b/c/1", "in/b/c/2", "x"], 2);
    const seen: number[] = [];
    expect(await moveFolder("ws", "vol", "in/", "out/", (n) => seen.push(n))).toBe(8);
    expect(v.sent).toEqual([
      { path: "in/", to: "out/" },
      { path: "in/1", to: "out/1", if_version: "v0" },
      { path: "in/2", to: "out/2", if_version: "v1" },
      { path: "in/3", to: "out/3", if_version: "v2" },
      { path: "in/a/", to: "out/a/" },
      { path: "in/b/", to: "out/b/" },
      { path: "in/b/1", to: "out/b/1", if_version: "v5" },
      { path: "in/b/c/", to: "out/b/c/" },
    ]);
    expect(seen).toEqual([1, 2, 3, 5, 6, 8]);
    expect(v.paths()).toEqual([
      "out/1",
      "out/2",
      "out/3",
      "out/a/1",
      "out/a/2",
      "out/b/1",
      "out/b/c/1",
      "out/b/c/2",
      "x",
    ]);
  });
  it("stops between calls when told to, and the same move again goes on", async () => {
    const v = volume(["in/1", "in/2", "in/a/1"], 1);
    let calls = 0;
    const stopped = await moveFolder("ws", "vol", "in/", "out/", undefined, () => calls++ < 2).catch((e: unknown) => e);
    expect(stopped).toBeInstanceOf(MoveStopped);
    expect(stopped).toMatchObject({ moved: 1, cause: undefined });
    expect(await moveFolder("ws", "vol", "in/", "out/")).toBe(2);
    expect(v.paths()).toEqual(["out/1", "out/2", "out/a/1"]);
  });
  it("is not taken apart when a part's new place holds the folder itself", async () => {
    const v = volume(["a/b/1", "a/b/b/1"], 1);
    await expect(moveFolder("ws", "vol", "a/b/", "a/")).rejects.toMatchObject({ errorClass: BIG });
    expect(v.sent).toHaveLength(1);
  });
  it("says how many files had moved when a part is refused; a first refusal is the server's own", async () => {
    vi.spyOn(api, "GET").mockResolvedValue(answers({ files: [{ ...file, path: "in/1" }], folders: ["in/a/"] }));
    const post = vi
      .spyOn(api, "POST")
      .mockRejectedValueOnce(refused(BIG))
      .mockResolvedValueOnce(answers({ moved: 1 }))
      .mockRejectedValue(refused("KRISHIV_FILE_CHANGED"));
    const e = await moveFolder("ws", "vol", "in/", "out/").catch((e: unknown) => e);
    expect(e).toBeInstanceOf(MoveStopped);
    expect(e).toMatchObject({ moved: 1, cause: { errorClass: "KRISHIV_FILE_CHANGED" } });
    expect(post).toHaveBeenCalledTimes(3);
    await expect(moveFolder("ws", "vol", "in/", "out/")).rejects.toBeInstanceOf(ApiError);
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
  it("an undo asks again while the file is busy, for at most 10 s from the click", async () => {
    vi.useFakeTimers();
    vi.spyOn(api, "GET").mockResolvedValue(answers({ versions: [], deleted: [gone("fil_1", V3)] }));
    const post = vi.spyOn(api, "POST");
    const busyFor = async (ms: number) => {
      post.mockClear();
      const from = Date.now();
      post.mockImplementation((() =>
        Date.now() - from < ms
          ? Promise.reject(refused("KRISHIV_FILE_BUSY"))
          : Promise.resolve(answers(file))) as never);
      const end = undoDelete("ws", "vol", "raw/a.csv", { file_id: "fil_1", version: V3 }).then(
        () => "back",
        (e: unknown) => (e as ApiError).errorClass,
      );
      await vi.runAllTimersAsync();
      return { end: await end, took: Date.now() - from, calls: post.mock.calls.length };
    };
    expect(await busyFor(700)).toEqual({ end: "back", took: 750, calls: 3 });
    expect(await busyFor(11_000)).toMatchObject({ end: "KRISHIV_FILE_BUSY", took: 10_000 });
  });
  it("an undo refused for another reason is not asked again", async () => {
    vi.spyOn(api, "GET").mockResolvedValue(answers({ versions: [], deleted: [gone("fil_1", V3)] }));
    const post = vi.spyOn(api, "POST").mockRejectedValue(refused("KRISHIV_FILE_CHANGED"));
    await expect(undoDelete("ws", "vol", "a", { file_id: "fil_1", version: V3 })).rejects.toBeInstanceOf(ApiError);
    expect(post).toHaveBeenCalledTimes(1);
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
  it("is a taken path only when the server names it", () => {
    const changed = { code: "conflict", class: "KRISHIV_FILE_CHANGED", message: "m", support_id: "s" };
    const of = (details?: unknown) => new ApiError(409, { ...changed, details } as never);
    expect(pathTaken(of({ taken: "raw/b.csv" }))).toBe(true);
    expect(pathTaken(of())).toBe(false);
    expect(pathTaken(of([{ field: "path", problem: "p" }]))).toBe(false);
    expect(pathTaken(new TypeError("no network"))).toBe(false);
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
