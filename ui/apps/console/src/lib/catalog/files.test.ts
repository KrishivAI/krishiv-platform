// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import {
  cleanPrefix,
  crumbs,
  DownloadFailed,
  downloadUrl,
  folderOf,
  levelOf,
  volumePath,
  MAX_FILE_BYTES,
  MAX_PARTS,
  MIN_PART_BYTES,
  PART_BYTES,
  partSizes,
  sha256Base64,
  uploadFile,
  UploadFailed,
  type FileEntry,
} from "./files.ts";

const MIB = 1024 * 1024;
const file = (path: string): FileEntry => ({
  path,
  file_id: "fil_1",
  size: 1,
  version: "00000000-0000-0000-0000-000000000002",
  modified_at: "2026-12-12T08:00:00Z",
});

describe("a volume's level", () => {
  it("takes the server's folders and files across the loaded pages", () => {
    const a = file("raw/a.csv");
    const b = file("raw/b.json");
    const pages = [{ files: [a], folders: ["raw/2025/"] }, { files: [b], folders: ["raw/2026/"] }, { files: [] }];
    expect(levelOf(pages, "raw/")).toEqual({ folders: ["2025", "2026"], files: [a, b] });
  });
  it("leaves out what is not one level under the prefix", () => {
    const pages = [
      { files: [file("x.csv"), file("raw/deep/y.csv")], folders: ["other/", "raw/a/b/", "raw/", "raw/c"] },
    ];
    expect(levelOf(pages, "raw/")).toEqual({ folders: [], files: [] });
    expect(levelOf(pages, "").files.map((f) => f.path)).toEqual(["x.csv"]);
  });
  it("keeps the names that start as asked, in the folder the listing looks in", () => {
    const pages = [{ files: [file("raw/order.csv"), file("raw/zone.csv")], folders: ["raw/old/", "raw/new/"] }];
    expect(levelOf(pages, "raw/", "o")).toEqual({ folders: ["old"], files: [file("raw/order.csv")] });
    expect(levelOf(pages, "raw/", "O")).toEqual({ folders: [], files: [] });
    expect(["", "ord", "raw/", "raw/ord"].map(folderOf)).toEqual(["", "", "raw/", "raw/"]);
  });
  it("turns an address prefix into a clean one and its breadcrumb", () => {
    expect(cleanPrefix(null)).toBe("");
    expect(cleanPrefix("/raw//2026/../")).toBe("raw/2026/");
    expect(crumbs("raw/2026/")).toEqual([
      { name: "raw", prefix: "raw/" },
      { name: "2026", prefix: "raw/2026/" },
    ]);
  });
});

describe("the path of a file for jobs and queries", () => {
  it("names the volume, a folder and a file", () => {
    expect(volumePath("main.raw.landing", "")).toBe("/Volumes/main/raw/landing");
    expect(volumePath("main.raw.landing", "in/")).toBe("/Volumes/main/raw/landing/in/");
    expect(volumePath("main.`my.raw`.landing", "in/a.csv")).toBe("/Volumes/main/my.raw/landing/in/a.csv");
  });

  it("has none when a name holds a slash", () => {
    expect(volumePath("main.`a/b`.landing", "x.csv")).toBeUndefined();
  });
});

describe("an upload's parts (the files API's plan rules)", () => {
  it("is one part for a small or empty file", () => {
    expect(partSizes(0)).toEqual([0]);
    expect(partSizes(10)).toEqual([10]);
  });
  it("cuts 8 MiB parts, the last one the rest", () => {
    expect(partSizes(20 * MIB)).toEqual([PART_BYTES, PART_BYTES, 4 * MIB]);
  });
  it("grows the part size to stay within 1,000 parts; every part but the last is at least 5 MiB", () => {
    const sizes = partSizes(MAX_FILE_BYTES) ?? [];
    expect(sizes.length).toBeLessThanOrEqual(MAX_PARTS);
    expect(sizes.slice(0, -1).every((s) => s >= MIN_PART_BYTES && s % MIB === 0)).toBe(true);
    expect(sizes.reduce((a, b) => a + b, 0)).toBe(MAX_FILE_BYTES);
  });
  it("refuses a file over 5 GB", () => {
    expect(partSizes(MAX_FILE_BYTES + 1)).toBeUndefined();
  });
  it("hashes a part as base64 SHA-256", async () => {
    expect(await sha256Base64(new TextEncoder().encode("abc").buffer as ArrayBuffer)).toBe(
      "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
    );
  });
});

describe("a page's own protocol", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });
  const linkTo = (url: string) =>
    vi.spyOn(api, "GET").mockResolvedValue({ data: { url }, response: new Response() } as never);

  it("follows an http link from an http page, not from an https one", async () => {
    linkTo("http://store.example/a");
    vi.stubGlobal("location", { protocol: "http:" });
    expect(await downloadUrl("acme", "vol_1", "a")).toBe("http://store.example/a");
    vi.stubGlobal("location", { protocol: "https:" });
    await expect(downloadUrl("acme", "vol_1", "a")).rejects.toEqual(new DownloadFailed("bad_url"));
    linkTo("https://store.example/a");
    expect(await downloadUrl("acme", "vol_1", "a")).toBe("https://store.example/a");
  });
  it("knows a store without download links by the refusal's class, not its code", async () => {
    const refuse = (error: object) => vi.spyOn(api, "GET").mockRejectedValue(new ApiError(409, error as never));
    const base = { code: "not_ready", message: "No links.", support_id: "s" };
    refuse({ ...base, class: "KRISHIV_FILE_URL_UNAVAILABLE" });
    await expect(downloadUrl("acme", "vol_1", "a")).rejects.toMatchObject({ reason: "folder_store" });
    refuse(base);
    await expect(downloadUrl("acme", "vol_1", "a")).rejects.toMatchObject({ reason: "request" });
  });
  it("keeps a part the store holds although its answer was lost", async () => {
    const answer = (data: unknown) => ({ data, response: new Response() }) as never;
    const post = vi
      .spyOn(api, "POST")
      .mockResolvedValueOnce(
        answer({ handle: "fwh_1", parts: [{ number: 1, url: "https://store.example/a", headers: [] }] }),
      )
      .mockResolvedValueOnce(answer(file("a")));
    vi.spyOn(api, "GET").mockResolvedValue(answer({ stored: [{ number: 1, etag: '"e1"' }], missing: [] }));
    const fetchPart = vi.fn<typeof fetch>().mockRejectedValue(new TypeError("Failed to fetch"));
    expect(await uploadFile("acme", "vol_1", "a", new Blob(["abc"]), { fetchPart })).toEqual(file("a"));
    expect(fetchPart).toHaveBeenCalledTimes(1);
    expect(post.mock.calls[1]?.[1]).toMatchObject({ body: { handle: "fwh_1", parts: [{ number: 1, etag: '"e1"' }] } });
  });
  it("gives up what the store holds when it is stopped, and does not ask whether the part arrived", async () => {
    const answer = (data: unknown) => ({ data, response: new Response() }) as never;
    const post = vi
      .spyOn(api, "POST")
      .mockResolvedValue(
        answer({ handle: "fwh_1", parts: [{ number: 1, url: "https://store.example/a", headers: [] }] }),
      );
    const stop = new AbortController();
    const fetchPart = vi.fn<typeof fetch>().mockImplementation(() => {
      stop.abort();
      return Promise.reject(new DOMException("Stopped", "AbortError"));
    });
    const sent = uploadFile("acme", "vol_1", "a", new Blob(["abc"]), { fetchPart, signal: stop.signal });
    await expect(sent).rejects.toEqual(new UploadFailed("stopped"));
    expect(post.mock.calls.map((call: unknown[]) => String(call[0]).split(":").pop())).toEqual(["upload", "abort"]);
  });
  it("a stop after the last part leaves no file: the upload is given up, not completed", async () => {
    const answer = (data: unknown) => ({ data, response: new Response() }) as never;
    const post = vi
      .spyOn(api, "POST")
      .mockResolvedValue(
        answer({ handle: "fwh_1", parts: [{ number: 1, url: "https://store.example/a", headers: [] }] }),
      );
    const stop = new AbortController();
    const fetchPart = vi.fn<typeof fetch>().mockImplementation(() => {
      // The store holds the part when the person stops.
      stop.abort();
      return Promise.resolve(new Response(null, { status: 200, headers: { etag: '"e1"' } }));
    });
    const sent = uploadFile("acme", "vol_1", "a", new Blob(["abc"]), { fetchPart, signal: stop.signal });
    await expect(sent).rejects.toEqual(new UploadFailed("stopped"));
    expect(post.mock.calls.map((call: unknown[]) => String(call[0]).split(":").pop())).toEqual(["upload", "abort"]);
  });
  it("says an upload needs a secure connection, and sends nothing", async () => {
    const post = vi.spyOn(api, "POST");
    vi.stubGlobal("crypto", {});
    await expect(uploadFile("acme", "vol_1", "a", new Blob(["abc"]))).rejects.toEqual(new UploadFailed("insecure"));
    expect(post).not.toHaveBeenCalled();
  });
});
