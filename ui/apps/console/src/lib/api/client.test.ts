// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, ifMatch, makeClient, retryAfterSeconds, serverAnswers } from "./client";
import { dataPlane } from "./data-plane";
import { IDEMPOTENT_OPERATIONS } from "./idempotent.gen";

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

it("a request that changes a source or a live table carries a key, so that a second try does nothing twice", () => {
  for (const path of [
    "w/{ws}/connections/{con}:cdc-check",
    "w/{ws}/cdc/slots/{slot}:drop",
    "w/{ws}/ingest/streams/{stream}:detach",
    "w/{ws}/ingest/streams/{stream}:resync",
    "w/{ws}/resync-requests/{resync}:confirm",
  ])
    expect(IDEMPOTENT_OPERATIONS.has(`POST /api/v1/${path}`), path).toBe(true);
});

describe("api client", () => {
  it("sends the CSRF header and returns typed data", async () => {
    const seen: Request[] = [];
    const client = makeClient({
      baseUrl: "http://console.test",
      fetch: fake(200, { password: true, passkey: false, oidc: [], device: false }, seen),
    });
    const { data } = await client.GET("/api/v1/auth/methods");
    expect(data?.password).toBe(true);
    expect(seen[0]?.headers.get("X-Krishiv-Csrf")).toBe("1");
  });

  it("turns the error object into an ApiError with code, class and support id", async () => {
    const body = { error: { code: "KRISHIV_UNAVAILABLE", class: "unavailable", message: "down", support_id: "abc" } };
    const client = makeClient({ baseUrl: "http://console.test", fetch: fake(503, body) });
    const err = await client.GET("/api/v1/auth/methods").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect(err).toMatchObject({
      status: 503,
      code: "KRISHIV_UNAVAILABLE",
      errorClass: "unavailable",
      supportId: "abc",
    });
  });

  it("keeps an answer that is not the error object as an ApiError of its status", async () => {
    const client = makeClient({ baseUrl: "http://console.test", fetch: fake(502, "<html>") });
    const err = await client.GET("/api/v1/auth/methods").catch((e: unknown) => e);
    expect(err).toMatchObject({ status: 502, code: "KRISHIV_UNKNOWN" });
  });

  it("does not take an error object whose class or support id is not a string", async () => {
    const body = { error: { code: "BAD", message: "Unavailable", class: 17, support_id: 23 } };
    const client = makeClient({ baseUrl: "http://console.test", fetch: fake(503, body) });
    const err = await client.GET("/api/v1/auth/methods").catch((e: unknown) => e);
    expect(err).toMatchObject({ status: 503, code: "KRISHIV_UNKNOWN", errorClass: "unknown", supportId: undefined });
  });

  it("reads a 429's wait from Retry-After, never from details", async () => {
    const body = { error: { code: "rate_limited", message: "slow down", details: { retry_after_seconds: 5 } } };
    const client = makeClient({ baseUrl: "http://console.test", fetch: fake(429, body, [], { "Retry-After": "600" }) });
    const err = await client.GET("/api/v1/auth/methods").catch((e: unknown) => e);
    expect(err).toMatchObject({ status: 429, retryAfterSeconds: 600 });
    const bare = makeClient({ baseUrl: "http://console.test", fetch: fake(429, body) });
    expect(await bare.GET("/api/v1/auth/methods").catch((e: unknown) => e)).toMatchObject({
      retryAfterSeconds: undefined,
    });
  });
});

describe("Idempotency-Key", () => {
  async function sent(call: (client: ReturnType<typeof makeClient>) => Promise<unknown>): Promise<string | null> {
    const seen: Request[] = [];
    await call(makeClient({ baseUrl: "http://console.test", fetch: fake(200, {}, seen) }));
    expect(seen).toHaveLength(1);
    return seen[0]?.headers.get("Idempotency-Key") ?? null;
  }

  it("is a new one on each request the server's document marks", async () => {
    const revoke = () => sent((c) => c.POST("/api/v1/me/sessions:revoke-all"));
    const [first, second] = [await revoke(), await revoke()];
    expect(first).toMatch(/^[0-9a-f-]{36}$/);
    expect(second).not.toBe(first);
  });

  it("is not sent with a password or a one-time code, though the document marks the operation", async () => {
    const password = { current: "a", new: "b" };
    expect(await sent((c) => c.POST("/api/v1/me/credentials/password:change", { body: password }))).toBeNull();
    expect([...IDEMPOTENT_OPERATIONS].filter((o) => /password|totp:finish|secrets/.test(o))).toEqual([]);
  });

  it("is not sent with a read", async () => {
    expect(await sent((c) => c.GET("/api/v1/auth/methods"))).toBeNull();
  });
});

describe("retryAfterSeconds", () => {
  it("takes delay-seconds and an HTTP date, and nothing else", () => {
    const now = Date.parse("2026-11-30T12:00:00Z");
    expect(retryAfterSeconds("120", now)).toBe(120);
    expect(retryAfterSeconds(" 7 ", now)).toBe(7);
    expect(retryAfterSeconds("Mon, 30 Nov 2026 12:01:30 GMT", now)).toBe(90);
    expect(retryAfterSeconds("Mon, 30 Nov 2026 11:59:00 GMT", now)).toBeUndefined();
    expect(retryAfterSeconds("0", now)).toBeUndefined();
    expect(retryAfterSeconds("-5", now)).toBeUndefined();
    expect(retryAfterSeconds("soon", now)).toBeUndefined();
    expect(retryAfterSeconds(null, now)).toBeUndefined();
  });
});

describe("ifMatch", () => {
  it("quotes the version as a strong ETag, the only form the server takes", () => {
    expect(ifMatch(7)).toEqual({ "If-Match": '"7"' });
    expect(ifMatch(0)).toEqual({ "If-Match": '"0"' });
  });
});

describe("data plane", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("sends the ticket and neither the cookie nor the CSRF header", async () => {
    vi.stubGlobal("location", { origin: "http://console.test" });
    const seen: Request[] = [];
    const res = await dataPlane(
      "/data/v1/files/x",
      "tk1",
      { method: "PUT", body: "SELECT 1", headers: { "If-Match": '"t0"' } },
      { fetch: fake(200, { ok: true }, seen) },
    );
    expect(res.ok).toBe(true);
    const r = seen[0];
    expect(r?.url).toBe("http://console.test/data/v1/files/x");
    expect(r?.method).toBe("PUT");
    expect(r?.credentials).toBe("omit");
    expect(r?.headers.get("Authorization")).toBe("Ticket tk1");
    expect(r?.headers.get("If-Match")).toBe('"t0"');
    expect(r?.headers.get("X-Krishiv-Csrf")).toBeNull();
  });

  it("refuses a URL on another origin before any request", async () => {
    vi.stubGlobal("location", { origin: "http://console.test" });
    const seen: Request[] = [];
    const err = await dataPlane(
      "https://elsewhere.test/f",
      "tk1",
      { method: "GET" },
      { fetch: fake(200, {}, seen) },
    ).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect(seen).toEqual([]);
  });

  it("turns an error answer into an ApiError", async () => {
    vi.stubGlobal("location", { origin: "http://console.test" });
    const body = { error: { code: "KRISHIV_FILE_CHANGED", class: "conflict", message: "changed" } };
    const err = await dataPlane("/data/v1/f", "tk1", { method: "PUT", body: "x" }, { fetch: fake(409, body) }).catch(
      (e: unknown) => e,
    );
    expect(err).toMatchObject({ status: 409, code: "KRISHIV_FILE_CHANGED" });
  });
});

describe("serverAnswers", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("is true for any answer, also an error", async () => {
    vi.stubGlobal("fetch", async () => new Response(null, { status: 503 }));
    expect(await serverAnswers()).toBe(true);
  });

  it("is false when the request fails", async () => {
    vi.stubGlobal("fetch", async () => Promise.reject(new TypeError("Failed to fetch")));
    expect(await serverAnswers()).toBe(false);
  });
});
