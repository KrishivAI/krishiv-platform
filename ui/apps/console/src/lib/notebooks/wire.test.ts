// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  keepRunningRequest,
  decodeMessage,
  encodeMessage,
  executeRequest,
  interruptRequest,
  numbering,
  replayReply,
  restartRequest,
  ticketFrame,
} from "./wire.ts";

describe("v1 framing", () => {
  it("round-trips a message with its buffers", () => {
    const msg = executeRequest("s-1", "c1", "print('ü')");
    const buf = new Uint8Array([1, 2, 3]).buffer;
    const back = decodeMessage(encodeMessage({ ...msg, buffers: [buf] }));
    expect(back?.channel).toBe("shell");
    expect(back?.header.msg_type).toBe("execute_request");
    expect(back?.content.code).toBe("print('ü')");
    expect(back?.metadata).toEqual({ cellId: "c1" });
    expect(Array.from(new Uint8Array(back?.buffers?.[0] ?? new ArrayBuffer(0)))).toEqual([1, 2, 3]);
  });

  it("writes Jupyter Server's layout: offset count, offsets, then the parts", () => {
    const frame = encodeMessage(interruptRequest("s"));
    const view = new DataView(frame);
    expect(Number(view.getBigUint64(0, true))).toBe(6);
    expect(Number(view.getBigUint64(8, true))).toBe(56);
    expect(Number(view.getBigUint64(48, true))).toBe(frame.byteLength);
    expect(new TextDecoder().decode(new Uint8Array(frame, 56, 7))).toBe("control");
  });

  it("refuses frames that are not messages", () => {
    expect(decodeMessage(new ArrayBuffer(4))).toBeUndefined();
    const bad = encodeMessage(interruptRequest("s"));
    new DataView(bad).setBigUint64(16, 99_999n, true);
    expect(decodeMessage(bad)).toBeUndefined();
  });
});

describe("messages", () => {
  it("restart is a shutdown request with restart", () => {
    const r = restartRequest("s");
    expect(r.channel).toBe("control");
    expect(r.content).toEqual({ restart: true });
  });

  it("keep running runs nothing, counts nothing and names no cell", () => {
    const m = keepRunningRequest("s1");
    expect([m.channel, m.header.msg_type, m.header.session]).toEqual(["shell", "execute_request", "s1"]);
    expect(m.content).toMatchObject({ code: "", silent: true, store_history: false, stop_on_error: false });
    expect(m.metadata).toEqual({});
  });

  it("carries the ticket as a JSON text frame", () => {
    expect(JSON.parse(ticketFrame("t-1"))).toEqual({ ticket: "t-1" });
  });

  it("reads the bridge's numbering only when whole", () => {
    const k = { execution: "e", kernel_no: 1, exec_no: 2, seq: 3, cell_id: "c" };
    expect(numbering({ metadata: { krishiv: k } })).toEqual({ ...k, stored: true });
    expect(numbering({ metadata: { krishiv: { ...k, stored: false } } })?.stored).toBe(false);
    expect(numbering({ metadata: { krishiv: { ...k, seq: -1 } } })).toBeUndefined();
    expect(numbering({ metadata: {} })).toBeUndefined();
  });

  it("keeps the whole rows of a replay answer", () => {
    const r = replayReply({
      cells: [
        { cell_id: "a", execution: "e", kernel_no: 1, exec_no: 1, acked_seq: null },
        { cell_id: "b", execution: "e" },
      ],
      lost: [{ cell_id: "a", execution: "e", count: 4 }, {}],
    });
    expect(r.cells.map((c) => c.cell_id)).toEqual(["a"]);
    expect(r.lost).toEqual([{ cell_id: "a", execution: "e", count: 4 }]);
  });
});
