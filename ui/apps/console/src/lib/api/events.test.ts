// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "./client";
import { EventStream, SseParser, type StreamState } from "./events";

describe("SseParser", () => {
  it("parses messages split across chunks, with ids, events and comments", () => {
    const p = new SseParser();
    expect(p.push(": hello\nid: 7\nda")).toEqual([]);
    expect(p.push('ta: {"type":"a"}\n\nevent: reload\ndata:\n\n')).toEqual([
      { id: "7", event: undefined, data: '{"type":"a"}' },
      { id: undefined, event: "reload", data: "" },
    ]);
  });
  it("joins data lines and accepts CRLF", () => {
    expect(new SseParser().push("data: a\r\ndata: b\r\n\r\n")).toEqual([
      { id: undefined, event: undefined, data: "a\nb" },
    ]);
  });
  it("holds a chunk's trailing \\r, so a CRLF split across chunks is one line end, not a blank line", () => {
    const p = new SseParser();
    expect(p.push("data: a\r")).toEqual([]);
    expect(p.push("\ndata: b\r\n\r\n")).toEqual([{ id: undefined, event: undefined, data: "a\nb" }]);
  });
});

/** A fake stream server: each open returns a stream the test writes into. */
function fakeServer() {
  const opens: { lastEventId?: string; push: (text: string) => void; end: () => void }[] = [];
  const open = vi.fn(async (_path: string, o: { signal: AbortSignal; lastEventId?: string }) => {
    let ctrl!: ReadableStreamDefaultController<Uint8Array>;
    const stream = new ReadableStream<Uint8Array>({ start: (c) => void (ctrl = c) });
    o.signal.addEventListener("abort", () => {
      try {
        ctrl.error(new DOMException("aborted", "AbortError"));
      } catch {
        // already closed
      }
    });
    opens.push({
      lastEventId: o.lastEventId,
      push: (t) => ctrl.enqueue(new TextEncoder().encode(t)),
      end: () => ctrl.close(),
    });
    return stream;
  });
  return { open, opens };
}

const flush = () => vi.advanceTimersByTimeAsync(0);

describe("EventStream (TA5.10)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  function make(open: ReturnType<typeof fakeServer>["open"]) {
    const states: StreamState[] = [];
    const cb = { onEvent: vi.fn(), onReload: vi.fn(), onResume: vi.fn(), onUnauthenticated: vi.fn() };
    const s = new EventStream({ path: "/api/v1/w/a/events?topics=x", open, onState: (v) => states.push(v), ...cb });
    return { s, states, ...cb };
  }

  it("delivers events and reconnects with Last-Event-ID after a drop", async () => {
    const srv = fakeServer();
    const { s, states, onEvent } = make(srv.open);
    s.start();
    await flush();
    srv.opens[0]!.push('id: 41\ndata: {"type":"compute.state","subject":{"type":"compute","id":"c1"}}\n\n');
    await flush();
    expect(onEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "compute.state" }));
    srv.opens[0]!.end();
    await flush();
    expect(states.at(-1)).toBe("reconnecting");
    await vi.advanceTimersByTimeAsync(1000);
    expect(srv.opens[1]?.lastEventId).toBe("41");
    expect(states.at(-1)).toBe("live");
    s.stop();
  });

  it("says polling after 30 s down, and keeps trying", async () => {
    const open = vi.fn(async () => {
      throw new TypeError("network");
    });
    const { s, states } = make(open as never);
    s.start();
    await vi.advanceTimersByTimeAsync(31_000);
    expect(states).toContain("reconnecting");
    await vi.advanceTimersByTimeAsync(15_000);
    expect(states.at(-1)).toBe("polling");
    expect(open.mock.calls.length).toBeGreaterThan(3);
    s.stop();
  });

  it("a reload answer refetches and forgets the position", async () => {
    const srv = fakeServer();
    const { s, onReload } = make(srv.open);
    s.start();
    await flush();
    srv.opens[0]!.push("id: 9\nevent: reload\ndata:\n\n");
    await flush();
    expect(onReload).toHaveBeenCalledOnce();
    srv.opens[0]!.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(srv.opens[1]?.lastEventId).toBeUndefined();
    s.stop();
  });

  it("closes after a minute hidden and resumes when shown", async () => {
    const srv = fakeServer();
    const { s, states, onResume } = make(srv.open);
    s.start();
    await flush();
    srv.opens[0]!.push('id: 3\ndata: {"type":"a"}\n\n');
    await flush();
    s.visibility(false);
    await vi.advanceTimersByTimeAsync(59_000);
    expect(states.at(-1)).toBe("live");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(states.at(-1)).toBe("closed");
    s.visibility(true);
    await flush();
    expect(onResume).toHaveBeenCalledOnce();
    expect(srv.opens[1]?.lastEventId).toBe("3");
    s.stop();
  });

  it("stops on a 401", async () => {
    const open = vi.fn(async () => {
      throw new ApiError(401, undefined);
    });
    const { s, onUnauthenticated } = make(open as never);
    s.start();
    await vi.advanceTimersByTimeAsync(5000);
    expect(onUnauthenticated).toHaveBeenCalledOnce();
    expect(open).toHaveBeenCalledOnce();
  });

  it.each([404, 405])(
    "gives up without a Reconnecting state when the server does not serve the stream (%i)",
    async (status) => {
      const open = vi.fn(async () => {
        throw new ApiError(status, undefined);
      });
      const { s, states } = make(open as never);
      s.start();
      await vi.advanceTimersByTimeAsync(60_000);
      expect(open).toHaveBeenCalledOnce();
      expect(states).not.toContain("reconnecting");
      expect(states.at(-1)).toBe("unserved");
      s.visibility(false);
      await vi.advanceTimersByTimeAsync(61_000);
      s.visibility(true);
      await flush();
      expect(open).toHaveBeenCalledOnce();
    },
  );
});
