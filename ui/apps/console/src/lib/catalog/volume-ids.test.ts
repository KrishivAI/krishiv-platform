// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog names a volume by its plain UUID; the files routes and a load take only its public id (`vol_…`) and
// answer 404 or 400 to anything else. Every call here goes through the console's own client to a server that is as
// strict, with the id as the catalog answers it.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FileEntry } from "./files.ts";

// The client takes the page's origin when it is loaded.
vi.hoisted(() => vi.stubGlobal("location", { origin: "http://console.test", protocol: "http:" }));
const { bringBack, deleteFile, moveFile, restoreVersion, versionsQuery } = await import("./fileActions.ts");
const { downloadUrl, filesQuery, uploadFile } = await import("./files.ts");
const { currentVersion, startLoad } = await import("./loads.ts");
const notebooks = await import("#lib/notebooks/calls.ts");

const WS = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const UUID = "01a2b4e6-64f8-7445-a6c0-78d4208b3aca";
const VOL = "vol_01matecs7reh2tdg3rtgg8pepa";
const V1 = "00000000-0000-0000-0000-000000000001";
const file: FileEntry = {
  path: "raw/a.csv",
  file_id: "fil_1",
  size: 3,
  version: V1,
  modified_at: "2026-12-12T08:00:00Z",
};
const load = {
  compute: "default",
  source: { volume: UUID, path: "raw/a.csv", version: V1 },
  format: { type: "csv" },
  mode: "preview",
} as unknown as Parameters<typeof startLoad>[1];

const PUBLIC = /^vol_[0-7][0-9a-hjkmnp-tv-z]{25}$/;
const FILES = `/api/v1/w/${WS}/volumes/${VOL}/files`;
let sent: string[];
/** What the server answers, by method and path; a volume that is not named by its public id is not found. */
let answers: Record<string, unknown>;

async function server(input: RequestInfo | URL): Promise<Response> {
  const request = input as Request;
  const path = new URL(request.url).pathname;
  const json = (status: number, value: unknown) => Response.json(value, { status });
  const call = `${request.method} ${path}`;
  sent.push(call);
  const refused = { error: { code: "not_found", class: "not_found", message: "No such volume.", support_id: "s" } };
  const named = path.endsWith("/table-loads")
    ? ((await request.clone().json()) as { source: { volume: string } }).source.volume
    : path.split("/")[6]?.replace(/:.*/, "");
  if (named === undefined || !PUBLIC.test(named)) return json(404, refused);
  return call in answers ? json(200, answers[call]) : json(500, {});
}

beforeEach(() => {
  sent = [];
  answers = {};
  vi.stubGlobal("fetch", vi.fn(server));
});
afterEach(() => {
  vi.unstubAllGlobals();
});

describe("a volume named by the catalog's id", () => {
  it("lists its files", async () => {
    answers[`GET ${FILES}`] = { files: [file], folders: ["raw/"] };
    const page = await filesQuery(WS, UUID, "").queryFn({ pageParam: undefined });
    expect(page).toEqual({ files: [file], folders: ["raw/"] });
    expect(sent).toEqual([`GET ${FILES}`]);
  });

  it("takes an upload, whose lost part is asked for again", async () => {
    const part = { number: 1, url: "https://store.example/p1", headers: [] };
    answers[`POST ${FILES}:upload`] = { handle: "fwh_1", parts: [part] };
    answers[`GET /api/v1/w/${WS}/volumes/${VOL}/uploads/fwh_1`] = { stored: [], missing: [part] };
    answers[`POST ${FILES}:complete`] = file;
    const fetchPart = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(new Response(null, { status: 403 }))
      .mockResolvedValueOnce(new Response(null, { headers: { ETag: '"e1"' } }));
    expect(await uploadFile(WS, UUID, "raw/a.csv", new Blob(["abc"]), { fetchPart })).toEqual(file);
    expect(sent).toEqual([
      `POST ${FILES}:upload`,
      `GET /api/v1/w/${WS}/volumes/${VOL}/uploads/fwh_1`,
      `POST ${FILES}:complete`,
    ]);
  });

  it("aborts an upload the store refuses", async () => {
    answers[`POST ${FILES}:upload`] = {
      handle: "fwh_1",
      parts: [{ number: 1, url: "https://store.example/p1", headers: [] }],
    };
    answers[`POST ${FILES}:abort`] = {};
    const fetchPart = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 500 }));
    await expect(uploadFile(WS, UUID, "raw/a.csv", new Blob(["abc"]), { fetchPart })).rejects.toMatchObject({
      step: "part",
    });
    expect(sent).toEqual([`POST ${FILES}:upload`, `POST ${FILES}:abort`]);
  });

  it("downloads, moves, deletes and restores a file, and lists its versions", async () => {
    const one = `${FILES}/raw%2Fa.csv`;
    const versions = { versions: [{ version: V1 }], deleted: [] };
    answers = {
      [`GET ${one}`]: { url: "http://store.example/a" },
      [`POST ${one}:move`]: { moved: 1 },
      [`DELETE ${one}`]: { file_id: "fil_1", version: V1 },
      [`POST ${one}:restore`]: file,
      [`GET ${one}/versions`]: versions,
    };
    // `afterEach` takes the page's address away with the other stand-ins.
    vi.stubGlobal("location", { origin: "http://console.test", protocol: "http:" });
    expect(await downloadUrl(WS, UUID, "raw/a.csv")).toBe("http://store.example/a");
    await moveFile(WS, UUID, "raw/a.csv", "b.csv", V1);
    await deleteFile(WS, UUID, file);
    await restoreVersion(WS, UUID, file, V1);
    const gone = { file_id: "fil_1", version: V1, versions: [{ version: V1 }] } as unknown as Parameters<
      typeof bringBack
    >[3];
    await bringBack(WS, UUID, "raw/a.csv", gone);
    await versionsQuery(WS, UUID, "raw/a.csv", "live").queryFn({ pageParam: undefined });
    expect(await currentVersion(WS, UUID, "raw/a.csv")).toBe(V1);
    expect((await notebooks.listVersions(WS, UUID, "raw/a.csv")).versions).toHaveLength(1);
    expect(await notebooks.restoreVersion(WS, UUID, "raw/a.csv", V1, V1)).toBe(V1);
    expect(sent).toHaveLength(9);
  });

  it("is loaded from", async () => {
    answers[`POST /api/v1/w/${WS}/table-loads`] = { id: "op_1" };
    expect(await startLoad(WS, load, "key")).toEqual({ id: "op_1" });
  });

  it("keeps a public id as it is", async () => {
    answers[`GET ${FILES}`] = { files: [], folders: [] };
    await filesQuery(WS, VOL, "").queryFn({ pageParam: undefined });
    expect(sent).toEqual([`GET ${FILES}`]);
  });
});
