// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  AUTOSAVE_IDLE_MS,
  Autosave,
  copyName,
  encodePath,
  FilesNotServed,
  isChanged,
  pathProblem,
  tabName,
  untitledName,
  type SaveState,
  type Written,
} from "./saved.ts";

const changed = { status: 409, code: "KRISHIV_FILE_CHANGED" };

describe("isChanged", () => {
  it("knows the refusal by its class, as the server sends it, or by its code", () => {
    expect(isChanged({ status: 409, code: "conflict", errorClass: "KRISHIV_FILE_CHANGED" })).toBe(true);
    expect(isChanged(changed)).toBe(true);
    expect(isChanged({ status: 409, code: "conflict", errorClass: "KRISHIV_FILE_BUSY" })).toBe(false);
  });
});

describe("file paths", () => {
  it("checks the catalog's rules before a call", () => {
    expect(pathProblem("late devices.sql")).toBeNull();
    expect(pathProblem("q/late.sql")).toBeNull();
    expect(pathProblem("")).toBe("empty");
    expect(pathProblem("q//a.sql")).toBe("segment");
    expect(pathProblem("q/../a.sql")).toBe("segment");
    expect(pathProblem("./a.sql")).toBe("segment");
    expect(pathProblem(".versions/a.sql")).toBe("reserved");
    expect(pathProblem(".staging")).toBe("reserved");
    expect(pathProblem("q/.versions")).toBeNull();
    expect(pathProblem("é".repeat(256))).toBeNull(); // 512 bytes is the limit, counted in UTF-8
    expect(pathProblem("é".repeat(256) + "a")).toBe("long");
  });

  it("names new and copied files", () => {
    expect(untitledName(1)).toBe("Untitled.sql");
    expect(untitledName(3)).toBe("Untitled 3.sql");
    expect(copyName("late devices.sql", 1)).toBe("late devices (copy).sql");
    expect(copyName("q/late.sql", 2)).toBe("q/late (copy 2).sql");
    expect(copyName("notes", 1)).toBe("notes (copy)");
    expect(copyName(".hidden", 1)).toBe(".hidden (copy)");
    expect(tabName(undefined)).toBe("Untitled");
    expect(tabName("q/late devices.sql")).toBe("late devices.sql");
  });

  it("encodes each segment of the editor route, not the slashes", () => {
    expect(encodePath("q/late devices.sql")).toBe("q/late%20devices.sql");
    expect(encodePath("a#b?.sql")).toBe("a%23b%3F.sql");
  });

  it("knows the changed answer", () => {
    expect(isChanged(changed)).toBe(true);
    expect(isChanged({ status: 412 })).toBe(true);
    expect(isChanged({ status: 409, code: "KRISHIV_FILE_BUSY" })).toBe(false);
    expect(isChanged(new Error("x"))).toBe(false);
    expect(isChanged(null)).toBe(false);
  });
});

type Call = { path: string; text: string; token: string | undefined };

function harness(
  answer: (c: Call, n: number) => Written | Promise<Written> = (c) => ({
    path: c.path,
    version_token: `t${c.text.length}`,
  }),
) {
  const calls: Call[] = [];
  const states: SaveState[] = [];
  const errors: unknown[] = [];
  const paths: string[] = [];
  const save = new Autosave({
    starter: "SELECT 1",
    io: {
      write: async (path, text, token) => {
        const c = { path, text, token };
        calls.push(c);
        return answer(c, calls.length);
      },
    },
    onState: (s, e) => {
      states.push(s);
      if (e !== undefined) errors.push(e);
    },
    onPath: (p) => paths.push(p),
  });
  return { save, calls, states, errors, paths };
}

describe("autosave", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("writes 2 s after the last change, once", async () => {
    const h = harness();
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 12");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS - 1);
    h.save.change("SELECT 123");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS - 1);
    expect(h.calls).toEqual([]);
    expect(h.save.state).toBe("dirty");
    await vi.advanceTimersByTimeAsync(1);
    expect(h.calls).toEqual([{ path: "a.sql", text: "SELECT 123", token: "t0" }]);
    expect(h.save.state).toBe("saved");
    expect(h.save.unsaved).toBe(false);
    // The next write sends the token the last one answered.
    h.save.change("SELECT 1234");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls[1]?.token).toBe("t10");
  });

  it("typing back to the saved text cancels the write", async () => {
    const h = harness();
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 12");
    h.save.change("SELECT 1");
    expect(h.save.state).toBe("saved");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS * 2);
    expect(h.calls).toEqual([]);
  });

  it("never saves an untouched starter; the first save creates the first free Untitled name", async () => {
    const h = harness((c, n) => {
      if (n < 3) throw changed; // Untitled.sql and Untitled 2.sql are taken
      return { path: c.path, version_token: "t1" };
    });
    expect(h.save.state).toBe("idle");
    await h.save.flush();
    expect(h.calls).toEqual([]);
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls.map((c) => [c.path, c.token])).toEqual([
      ["Untitled.sql", undefined],
      ["Untitled 2.sql", undefined],
      ["Untitled 3.sql", undefined],
    ]);
    expect(h.paths).toEqual(["Untitled 3.sql"]);
    expect(h.save.path).toBe("Untitled 3.sql");
    expect(h.save.state).toBe("saved");
  });

  it("a changed file stops saving and keeps the text until the person decides", async () => {
    const h = harness((c) => {
      if (c.path === "a.sql") throw changed;
      return { path: c.path, version_token: "c1" };
    });
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.save.state).toBe("conflict");
    h.save.change("SELECT 3");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS * 3);
    expect(h.calls).toHaveLength(1); // nothing is retried blindly
    expect(h.save.unsaved).toBe(true);
    await h.save.saveCopy();
    expect(h.calls[1]).toEqual({ path: "a (copy).sql", text: "SELECT 3", token: undefined });
    expect(h.save.path).toBe("a (copy).sql");
    expect(h.paths).toEqual(["a (copy).sql"]);
    expect(h.save.state).toBe("saved");
  });

  it("reloading a conflicted file takes the new text and token", async () => {
    const h = harness((c) => {
      if (c.token === "t0") throw changed;
      return { path: c.path, version_token: "t2" };
    });
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.save.state).toBe("conflict");
    h.save.opened("a.sql", "SELECT 9", "t1");
    expect(h.save.state).toBe("saved");
    h.save.change("SELECT 10");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls[1]).toEqual({ path: "a.sql", text: "SELECT 10", token: "t1" });
  });

  it("a failed write says so and the next change tries again", async () => {
    let fail = true;
    const h = harness((c) => {
      if (fail) throw { status: 503, code: "KRISHIV_UNAVAILABLE" };
      return { path: c.path, version_token: "t1" };
    });
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.save.state).toBe("failed");
    expect(h.errors).toHaveLength(1);
    fail = false;
    h.save.change("SELECT 22");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.save.state).toBe("saved");
    expect(h.calls[1]?.token).toBe("t0");
  });

  it("a server without files: no Couldn't save, no further writes, and the text counts as unsaved (rc.1 audit, EX-P1)", async () => {
    const h = harness(() => {
      throw new FilesNotServed();
    });
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls).toHaveLength(1);
    expect(h.save.state).toBe("unserved");
    expect(h.states).not.toContain("failed");
    expect(h.save.unsaved).toBe(true);
    h.save.change("SELECT 22");
    await h.save.flush();
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS * 3);
    expect(h.calls).toHaveLength(1);
    expect(h.save.state).toBe("unserved");
  });

  it("edits during a write are saved after it, one write at a time", async () => {
    let release: (() => void) | undefined;
    const h = harness(
      (c, n) =>
        new Promise<Written>((ok) => {
          const w = { path: c.path, version_token: `t${n}` };
          if (n === 1) release = () => ok(w);
          else ok(w);
        }),
    );
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.save.state).toBe("saving");
    h.save.change("SELECT 3");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls).toHaveLength(1);
    release?.();
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls).toEqual([
      { path: "a.sql", text: "SELECT 2", token: "t0" },
      { path: "a.sql", text: "SELECT 3", token: "t1" },
    ]);
    expect(h.save.state).toBe("saved");
  });

  it("typing during a write that ends early leaves one timer: the save waits 2 s after the last key", async () => {
    let release: (() => void) | undefined;
    const h = harness(
      (c, n) =>
        new Promise<Written>((ok) => {
          const w = { path: c.path, version_token: `t${n}` };
          if (n === 1) release = () => ok(w);
          else ok(w);
        }),
    );
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    h.save.change("SELECT 3"); // arms a timer while the write is in flight
    release?.(); // the write ends before that timer fires and arms its own
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS / 2);
    h.save.change("SELECT 4");
    // The first timer's deadline passes: no write yet, the last key was under 2 s ago.
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS - 1);
    expect(h.calls).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.calls.map((c) => c.text)).toEqual(["SELECT 2", "SELECT 4"]);
  });

  it("typing or a flush during Save as a copy goes to the copy after it, never to the changed file", async () => {
    let release: (() => void) | undefined;
    const h = harness((c) => {
      if (c.path === "a.sql") throw changed;
      const w = { path: c.path, version_token: `c${c.text.length}` };
      if (c.text === "SELECT 2") return new Promise<Written>((ok) => (release = () => ok(w)));
      return w;
    });
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.save.state).toBe("conflict");
    const copy = h.save.saveCopy();
    await vi.advanceTimersByTimeAsync(0);
    h.save.change("SELECT 33");
    const flushed = h.save.flush();
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls.map((c) => c.path)).toEqual(["a.sql", "a (copy).sql"]);
    release?.();
    await copy;
    await flushed;
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls.slice(1)).toEqual([
      { path: "a (copy).sql", text: "SELECT 2", token: undefined },
      { path: "a (copy).sql", text: "SELECT 33", token: "c8" },
    ]);
    expect(h.save.state).toBe("saved");
  });

  it("a text undone while its write is on the way counts as unsaved, and is written after it", async () => {
    let release: (() => void) | undefined;
    const h = harness((c, n) => {
      const w = { path: c.path, version_token: `t${n}` };
      return n === 1 ? new Promise<Written>((ok) => (release = () => ok(w))) : w;
    });
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    h.save.change("SELECT 1");
    expect(h.save.unsaved).toBe(true);
    release?.();
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls.map((c) => c.text)).toEqual(["SELECT 2", "SELECT 1"]);
    expect(h.save.unsaved).toBe(false);
  });

  it("a write without a clear answer may have happened: the text undone since is written again", async () => {
    const h = harness((c, n) => {
      if (n === 1) throw { status: 503 };
      return { path: c.path, version_token: "t1" };
    });
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    h.save.change("SELECT 1");
    expect(h.save.unsaved).toBe(true);
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.calls.map((c) => c.text)).toEqual(["SELECT 2", "SELECT 1"]);
    expect(h.save.unsaved).toBe(false);
  });

  it("a refused write stored nothing: the text undone since is saved as it is", async () => {
    const h = harness(() => {
      throw { status: 403 };
    });
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS);
    expect(h.save.state).toBe("failed");
    h.save.change("SELECT 1");
    expect(h.save.state).toBe("saved");
    expect(h.save.unsaved).toBe(false);
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS * 2);
    expect(h.calls).toHaveLength(1);
  });

  it("flush writes at once; dispose forgets a write in flight", async () => {
    const h = harness();
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await h.save.flush();
    expect(h.calls).toHaveLength(1);
    h.save.change("SELECT 3");
    h.save.dispose();
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS * 2);
    expect(h.calls).toHaveLength(1);
  });

  it("a disposed autosave writes nothing more: no flush, no change", async () => {
    const h = harness();
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    h.save.dispose();
    await h.save.flush();
    h.save.change("SELECT 3");
    await vi.advanceTimersByTimeAsync(AUTOSAVE_IDLE_MS * 2);
    expect(h.calls).toHaveLength(0);
    expect(h.save.unsaved).toBe(true);
  });

  it("typing dropped before its write was sent is not sent", async () => {
    for (const path of ["a.sql", undefined]) {
      const h = harness();
      if (path) h.save.opened(path, "SELECT 1", "t0");
      h.save.change("SELECT 2");
      const flushed = h.save.flush();
      h.save.drop();
      await flushed;
      expect(h.calls).toHaveLength(0);
    }
  });

  it("a copy whose text was dropped is not sent, nor under the next name", async () => {
    for (const taken of [false, true]) {
      const h = harness((c) => {
        if (c.path === "a.sql") return Promise.reject(changed);
        h.save.drop();
        return Promise.reject(changed);
      });
      h.save.opened("a.sql", "SELECT 1", "t0");
      h.save.change("SELECT 2");
      await h.save.flush();
      const copied = h.save.saveCopy();
      if (!taken) h.save.drop();
      await copied;
      expect(h.calls.map((c) => c.path)).toEqual(taken ? ["a.sql", "a (copy).sql"] : ["a.sql"]);
    }
  });

  it("typing whose page was left while it is checked is still written", async () => {
    const h = harness();
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    const flushed = h.save.flush();
    h.save.dispose();
    await flushed;
    expect(h.calls).toHaveLength(1);
  });

  it("a query that a project manages is not written again: its text can be saved as a copy", async () => {
    const h = harness((c) =>
      c.path === "a.sql"
        ? Promise.reject({ status: 409, errorClass: "KRISHIV_OBJECT_MANAGED_BY_PROJECT" })
        : Promise.resolve({ path: c.path, version_token: "t1" }),
    );
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    await h.save.flush();
    expect(h.save.state).toBe("conflict");
    await h.save.flush();
    expect(h.calls).toHaveLength(1);
    await h.save.saveCopy();
    expect(h.save.path).toBe("a (copy).sql");
  });

  it("a flush that waited for a failing write sends nothing once the typing was dropped", async () => {
    let fail: (e: unknown) => void = () => {};
    const h = harness(() => new Promise<Written>((_, reject) => (fail = reject)));
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    const first = h.save.flush();
    await vi.advanceTimersByTimeAsync(0); // the write is on its way
    h.save.change("SELECT 3");
    const waiting = h.save.flush();
    h.save.dispose();
    fail(new Error("offline"));
    await Promise.all([first, waiting]);
    expect(h.calls).toHaveLength(1);
  });

  it("a flush that waited for a write refused as changed leaves the choice to the person", async () => {
    let fail: (e: unknown) => void = () => {};
    const h = harness(() => new Promise<Written>((_, reject) => (fail = reject)));
    h.save.opened("a.sql", "SELECT 1", "t0");
    h.save.change("SELECT 2");
    const first = h.save.flush();
    await vi.advanceTimersByTimeAsync(0); // the write is on its way
    h.save.change("SELECT 3");
    const waiting = h.save.flush();
    fail(changed);
    await Promise.all([first, waiting]);
    expect(h.calls).toHaveLength(1);
    expect(h.save.state).toBe("conflict");
  });
});
