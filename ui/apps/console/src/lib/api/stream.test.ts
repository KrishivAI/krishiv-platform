// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, workspaceIds } from "./client.ts";
import { EventParser, events, type StreamEvent } from "./stream.ts";

describe("EventParser", () => {
  const TEXT = ': keep-alive\n\nevent: line\nid: 12\ndata: {"a":1}\n\nevent: end\ndata: one\ndata:two\n\n';
  const WANT: StreamEvent[] = [
    { event: "line", id: "12", data: '{"a":1}' },
    { event: "end", data: "one\ntwo" },
  ];

  it("reads events, skips comments and joins data lines", () => {
    expect(new EventParser().push(TEXT)).toEqual(WANT);
  });

  it("gives the same events wherever the text is cut, with each line ending", () => {
    for (const text of [TEXT, TEXT.replaceAll("\n", "\r\n"), TEXT.replaceAll("\n", "\r")]) {
      for (let cut = 0; cut <= text.length; cut += 1) {
        const parser = new EventParser();
        // The last CR waits for what follows, so one more comment is sent.
        const got = [...parser.push(text.slice(0, cut)), ...parser.push(text.slice(cut)), ...parser.push(":\n")];
        expect(got, `cut at ${cut}`).toEqual(WANT);
      }
    }
  });

  it("keeps an event that has not ended, and names an unnamed one", () => {
    const parser = new EventParser();
    expect(parser.push("data: x\n")).toEqual([]);
    expect(parser.push("\n")).toEqual([{ event: "message", data: "x" }]);
  });
});

describe("events", () => {
  afterEach(() => vi.restoreAllMocks());
  const PATH = "/api/v1/w/ws_1/runs/run_1/logs?task=a%20b&follow=true";

  it("asks once with the CSRF header and the last id, and decodes a character cut in two", async () => {
    vi.spyOn(workspaceIds, "inPath").mockImplementation((path) => Promise.resolve(path.replace("ws_1", "ws_id")));
    vi.stubGlobal("location", { origin: "http://console.test" });
    const bytes = new TextEncoder().encode("id: 1\ndata: é\n\n");
    const asked: Request[] = [];
    const fetch = (request: RequestInfo | URL) => {
      asked.push(request as Request);
      const body = new ReadableStream<Uint8Array>({
        start(c) {
          c.enqueue(bytes.slice(0, 13));
          c.enqueue(bytes.slice(13));
          c.close();
        },
      });
      return Promise.resolve(new Response(body));
    };
    const got: StreamEvent[] = [];
    for await (const some of events(PATH, { lastId: "7", fetch })) got.push(...some);
    expect(got).toEqual([{ event: "message", id: "1", data: "é" }]);
    expect(asked).toHaveLength(1);
    expect(asked[0]!.url).toBe("http://console.test/api/v1/w/ws_id/runs/run_1/logs?task=a%20b&follow=true");
    expect(asked[0]!.headers.get("X-Krishiv-Csrf")).toBe("1");
    expect(asked[0]!.headers.get("Last-Event-ID")).toBe("7");
    vi.unstubAllGlobals();
  });

  it("throws the server's error object, with the wait it asks for", async () => {
    vi.spyOn(workspaceIds, "inPath").mockImplementation((path) => Promise.resolve(path));
    vi.stubGlobal("location", { origin: "http://console.test" });
    const error = { code: "KRISHIV_TOO_MANY_STREAMS", message: "Too many.", support_id: "s" };
    const fetch = () => Promise.resolve(Response.json({ error }, { status: 429, headers: { "Retry-After": "10" } }));
    const failure = await events(PATH, { fetch })
      .next()
      .catch((e: unknown) => e);
    expect(failure).toBeInstanceOf(ApiError);
    expect(failure).toMatchObject({ status: 429, code: "KRISHIV_TOO_MANY_STREAMS", retryAfterSeconds: 10 });
    vi.unstubAllGlobals();
  });
});
