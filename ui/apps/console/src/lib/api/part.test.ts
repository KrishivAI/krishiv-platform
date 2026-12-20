// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "./client";
import { putPart } from "./part";

function fake(
  status: number,
  body: unknown,
  seen: Request[] = [],
  extra: Record<string, string> = {},
): typeof globalThis.fetch {
  return async (input: RequestInfo | URL) => {
    seen.push(input as Request);
    return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json", ...extra } });
  };
}

describe("an upload part", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("goes to the store's address with its signed headers, no cookie and no CSRF header", async () => {
    vi.stubGlobal("location", { origin: "http://console.test", protocol: "http:" });
    const seen: Request[] = [];
    const res = await putPart(
      "http://store.test:9000/vol/p1?sig=x",
      new Blob(["abc"]),
      [
        ["content-length", "3"],
        ["x-amz-checksum-sha256", "h1"],
      ],
      { fetch: fake(200, {}, seen, { ETag: '"e1"' }) },
    );
    expect(res.headers.get("etag")).toBe('"e1"');
    const r = seen[0];
    expect(r?.url).toBe("http://store.test:9000/vol/p1?sig=x");
    expect(r?.method).toBe("PUT");
    expect(r?.credentials).toBe("omit");
    expect(r?.headers.get("x-amz-checksum-sha256")).toBe("h1");
    expect(r?.headers.get("content-length")).toBeNull();
    expect(r?.headers.get("X-Krishiv-Csrf")).toBeNull();
  });

  it("refuses http from an https page, user info, another scheme or a relative URL before any request", async () => {
    vi.stubGlobal("location", { origin: "https://console.test", protocol: "https:" });
    const seen: Request[] = [];
    for (const url of ["http://store.test/p", "https://u:p@store.test/p", "ftp://store.test/p", "/p"]) {
      const err = await putPart(url, new Blob([]), [], { fetch: fake(200, {}, seen) }).catch((e: unknown) => e);
      expect(err).toBeInstanceOf(ApiError);
    }
    expect(seen).toEqual([]);
  });
});
