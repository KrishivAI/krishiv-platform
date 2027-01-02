// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  BACKOFF_MS,
  KERNEL_GONE,
  KernelConnection,
  RENEW_MS,
  socketUrl,
  type ConnectionState,
  type SocketLike,
} from "./kernel.ts";
import { decodeMessage, encodeMessage, executeRequest, message, SUBPROTOCOL, type JupyterMessage } from "./wire.ts";

class FakeSocket implements SocketLike {
  binaryType: BinaryType = "blob";
  readyState = 0;
  sent: (string | ArrayBuffer)[] = [];
  onopen: SocketLike["onopen"] = null;
  onmessage: SocketLike["onmessage"] = null;
  onclose: SocketLike["onclose"] = null;
  onerror: SocketLike["onerror"] = null;
  constructor(
    readonly url: string,
    readonly protocol: string,
  ) {}
  send(d: string | ArrayBuffer) {
    this.sent.push(d);
  }
  close() {
    this.readyState = 3;
  }
  open() {
    this.readyState = 1;
    this.onopen?.({} as Event);
  }
  receive(m: JupyterMessage) {
    this.onmessage?.({ data: encodeMessage(m) } as MessageEvent);
  }
  drop(reason = "") {
    this.readyState = 3;
    this.onclose?.({ code: 4000, reason } as CloseEvent);
  }
  frames() {
    return this.sent.map((d) => (typeof d === "string" ? JSON.parse(d) : decodeMessage(d)?.header.msg_type));
  }
}

const flush = () => vi.advanceTimersByTimeAsync(0);
const reply = message("k", "control", "krishiv_replay_reply", { cells: [], lost: [] });

function setup(opts: { ticket?: () => Promise<string> } = {}) {
  const sockets: FakeSocket[] = [];
  const states: ConnectionState["kind"][] = [];
  const got: string[] = [];
  let tickets = 0;
  const c = new KernelConnection(
    {
      url: "wss://console.test/k/k1/channels",
      ticket: opts.ticket ?? (async () => `t${++tickets}`),
      shown: async () => [{ cell_id: "c", execution: "e", seq: 2 }],
      onReplay: () => got.push("replay"),
      onMessage: (m) => got.push(m.header.msg_type),
      onState: (s) => states.push(s.kind),
      isGone: (e) => e === "gone",
      open: (u, p) => {
        const s = new FakeSocket(u, p);
        sockets.push(s);
        return s;
      },
    },
    "page-session",
  );
  return { c, sockets, states, got };
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

describe("KernelConnection", () => {
  it("sends the ticket first, then the replay request naming what the page shows", async () => {
    const { c, sockets, states } = setup();
    c.start();
    const s = sockets[0] as FakeSocket;
    expect(s.protocol).toBe(SUBPROTOCOL);
    expect(s.url).not.toContain("t1");
    s.open();
    await flush();
    expect(s.frames()).toEqual([{ ticket: "t1" }, "krishiv_replay_request"]);
    const req = decodeMessage(s.sent[1] as ArrayBuffer);
    expect(req?.content).toEqual({ executions: [{ cell_id: "c", execution: "e", seq: 2 }] });
    expect(states).toEqual(["connecting"]);
  });

  it("passes nothing on before the replay answer, then sends what was queued", async () => {
    const { c, sockets, states, got } = setup();
    c.start();
    const s = sockets[0] as FakeSocket;
    c.send(executeRequest("page-session", "c", "1"));
    s.open();
    await flush();
    s.receive(message("k", "iopub", "status", { execution_state: "idle" }));
    s.receive(reply);
    s.receive(message("k", "iopub", "stream", {}));
    expect(got).toEqual(["replay", "stream"]);
    expect(states.at(-1)).toBe("open");
    expect(s.frames().at(-1)).toBe("execute_request");
  });

  it("renews the ticket on the open socket every 45 s", async () => {
    const { c, sockets } = setup();
    c.start();
    const s = sockets[0] as FakeSocket;
    s.open();
    await flush();
    s.receive(reply);
    await vi.advanceTimersByTimeAsync(RENEW_MS);
    expect(s.frames().at(-1)).toEqual({ ticket: "t2" });
  });

  it("reconnects after a drop with a fresh ticket and a new replay", async () => {
    const { c, sockets, states } = setup();
    c.start();
    const s = sockets[0] as FakeSocket;
    s.open();
    await flush();
    s.receive(reply);
    s.drop();
    expect(states.at(-1)).toBe("reconnecting");
    await vi.advanceTimersByTimeAsync(BACKOFF_MS[0]);
    const s2 = sockets[1] as FakeSocket;
    s2.open();
    await flush();
    expect(s2.frames()).toEqual([{ ticket: "t2" }, "krishiv_replay_request"]);
  });

  it("takes back a message that waits for the socket, and only that one", async () => {
    const { c, sockets } = setup();
    c.start();
    const [a, b] = [message("p", "shell", "execute_request", {}), message("p", "shell", "kernel_info_request", {})];
    c.send(a);
    c.send(b);
    expect(c.unsend(a.header.msg_id)).toBe(true);
    expect(c.unsend(a.header.msg_id)).toBe(false);
    const s = sockets[0] as FakeSocket;
    s.open();
    await flush();
    s.receive(reply);
    expect(s.frames().slice(2)).toEqual(["kernel_info_request"]);
    expect(c.unsend(b.header.msg_id)).toBe(false);
  });

  it("waits longer after each failed attempt", async () => {
    const { c, sockets } = setup();
    c.start();
    (sockets[0] as FakeSocket).drop();
    await vi.advanceTimersByTimeAsync(BACKOFF_MS[0]);
    (sockets[1] as FakeSocket).drop();
    await vi.advanceTimersByTimeAsync(BACKOFF_MS[0]);
    expect(sockets).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(BACKOFF_MS[1] - BACKOFF_MS[0]);
    expect(sockets).toHaveLength(3);
  });

  it("ends when the relay says the kernel is gone", async () => {
    const { c, sockets, states } = setup();
    c.start();
    (sockets[0] as FakeSocket).open();
    await flush();
    (sockets[0] as FakeSocket).drop(KERNEL_GONE);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(states.at(-1)).toBe("gone");
    expect(sockets).toHaveLength(1);
  });

  it("ends when the ticket request says the kernel is gone", async () => {
    const { c, sockets, states } = setup({ ticket: () => Promise.reject("gone") });
    c.start();
    (sockets[0] as FakeSocket).open();
    await flush();
    expect(states.at(-1)).toBe("gone");
  });

  it("close stops everything", async () => {
    const { c, sockets, states } = setup();
    c.start();
    c.close();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(states.at(-1)).toBe("closed");
    expect(sockets).toHaveLength(1);
  });
});

it("builds the socket's address on the console's origin", () => {
  expect(socketUrl("/k/k1/channels", { protocol: "https:", host: "c.test" })).toBe("wss://c.test/k/k1/channels");
  expect(socketUrl("/k/k1/channels", { protocol: "http:", host: "localhost:4177" })).toBe(
    "ws://localhost:4177/k/k1/channels",
  );
});
