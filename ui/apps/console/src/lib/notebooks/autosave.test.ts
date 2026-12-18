// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { NotebookSaver, RETRY_FIRST_MS, SAVE_EVERY_MS, type NotebookSaveState, type Timers } from "./autosave.ts";

/** Timers the test moves by hand. */
function fakeTimers() {
  let now = 0;
  const pending = new Map<number, { at: number; fn: () => void }>();
  let next = 1;
  const timers: Timers = {
    set: (fn, ms) => {
      const id = next++;
      pending.set(id, { at: now + ms, fn });
      return id;
    },
    clear: (h) => void pending.delete(h as number),
  };
  async function advance(ms: number) {
    now += ms;
    for (const [id, t] of [...pending].sort((a, b) => a[1].at - b[1].at)) {
      if (t.at > now) continue;
      pending.delete(id);
      t.fn();
      await new Promise((r) => setTimeout(r, 0));
    }
    await new Promise((r) => setTimeout(r, 0));
  }
  return { timers, advance, pending };
}

function setup(write: (text: string, token: string) => Promise<string>) {
  const t = fakeTimers();
  const states: NotebookSaveState["kind"][] = [];
  const saver = new NotebookSaver({
    write,
    onState: (s) => states.push(s.kind),
    text: "v0",
    token: "t0",
    timers: t.timers,
  });
  return { saver, states, ...t };
}

const conflict = (code: string, details?: unknown) =>
  new ApiError(409, { code, class: "conflict", message: "x", details } as never);

describe("the notebook's autosave", () => {
  it("saves at most once every 5 s while typing, with the token it read, then the one it got", async () => {
    const calls: [string, string][] = [];
    const { saver, advance } = setup(async (text, token) => {
      calls.push([text, token]);
      return `t${calls.length}`;
    });
    saver.change("v1");
    await advance(2_000);
    saver.change("v2");
    await advance(2_000);
    saver.change("v3");
    expect(calls).toEqual([]);
    await advance(1_000);
    expect(calls).toEqual([["v3", "t0"]]);
    expect(saver.state.kind).toBe("saved");
    // A restore sends the head the page last saved as its `if_version`.
    expect(saver.token).toBe("t1");
    saver.change("v4");
    await advance(SAVE_EVERY_MS);
    expect(calls).toEqual([
      ["v3", "t0"],
      ["v4", "t1"],
    ]);
  });

  it("is saved again when the text comes back to what was saved", async () => {
    const { saver, states, advance } = setup(async () => "t1");
    saver.change("v1");
    saver.change("v0");
    await advance(SAVE_EVERY_MS);
    expect(states).toEqual(["dirty", "saved"]);
  });

  it("saves the typing that came during a save after another 5 s", async () => {
    let release: (t: string) => void = () => {};
    const texts: string[] = [];
    const { saver, advance } = setup(
      (text) =>
        new Promise((r) => {
          texts.push(text);
          release = r;
        }),
    );
    saver.change("v1");
    await advance(SAVE_EVERY_MS);
    saver.change("v2");
    release("t1");
    await advance(0);
    expect(saver.state.kind).toBe("dirty");
    await advance(SAVE_EVERY_MS);
    expect(texts).toEqual(["v1", "v2"]);
  });

  it("retries a failed save, backing off, and says so", async () => {
    let fail = 2;
    const { saver, states, advance } = setup(async () => {
      if (fail-- > 0) throw new ApiError(503, undefined);
      return "t1";
    });
    saver.change("v1");
    await advance(SAVE_EVERY_MS);
    expect(saver.state.kind).toBe("retrying");
    await advance(RETRY_FIRST_MS);
    expect(saver.state.kind).toBe("retrying");
    await advance(RETRY_FIRST_MS);
    expect(saver.state.kind).toBe("retrying");
    await advance(RETRY_FIRST_MS);
    expect(saver.state.kind).toBe("saved");
    expect(states.filter((s) => s === "saving")).toHaveLength(3);
  });

  it("stops at a stale version until reloaded", async () => {
    const texts: string[] = [];
    let refuse = true;
    const { saver, advance } = setup(async (text, token) => {
      texts.push(`${text}@${token}`);
      if (refuse) throw conflict("KRISHIV_NOTEBOOK_CHANGED");
      return "t9";
    });
    saver.change("v1");
    await advance(SAVE_EVERY_MS);
    expect(saver.state.kind).toBe("changed");
    saver.change("v2");
    await advance(SAVE_EVERY_MS * 3);
    expect(texts).toEqual(["v1@t0"]);
    refuse = false;
    saver.reloaded("theirs", "t5");
    saver.change("mine");
    await advance(SAVE_EVERY_MS);
    expect(texts).toEqual(["v1@t0", "mine@t5"]);
  });

  it("stops for good when someone took editing over, naming them", async () => {
    let last: NotebookSaveState | undefined;
    const t = fakeTimers();
    const saver = new NotebookSaver({
      write: async () => {
        throw conflict("KRISHIV_NOTEBOOK_BEING_EDITED", { holder: { id: "usr_b", name: "Bea" } });
      },
      onState: (s) => (last = s),
      text: "v0",
      token: "t0",
      timers: t.timers,
    });
    saver.change("v1");
    await t.advance(SAVE_EVERY_MS);
    expect(last).toEqual({ kind: "taken-over", holder: { id: "usr_b", name: "Bea" } });
    expect(saver.stopped).toBe(true);
    await saver.flush();
    expect(t.pending.size).toBe(0);
  });

  it("flushes at once and does nothing after dispose", async () => {
    const texts: string[] = [];
    const { saver, pending } = setup(async (text) => {
      texts.push(text);
      return "t1";
    });
    saver.change("v1");
    await saver.flush();
    expect(texts).toEqual(["v1"]);
    saver.dispose();
    saver.change("v2");
    await saver.flush();
    expect(texts).toEqual(["v1"]);
    expect(pending.size).toBe(0);
  });
});
