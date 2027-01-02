// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { alertOf, readTables, slotNameOk, slotRow, type Slot } from "./slots.ts";

const GIB = 2 ** 30;
const NOW = Date.parse("2027-01-01T12:00:00Z");
/** A slot with a bound of 100 GiB, all of it left, on a server that writes nothing. */
const slot = (over: Partial<Slot> = {}): Slot => ({
  id: "slt_1",
  connection_id: "con_1",
  slot_name: "billing",
  origin: "watched",
  state: "active",
  created_at: "2026-12-01T00:00:00Z",
  checked_at: "2027-01-01T11:59:30Z",
  active: true,
  wal_status: "reserved",
  safe_wal_size: 100 * GIB,
  wal_bound: 100 * GIB,
  retained_wal_bytes: 0,
  wal_rate: 0,
  ...over,
});
const row = (over: Partial<Slot> = {}) => slotRow(slot(over), NOW, "en", (at) => at);

describe("the alert lines are the server's (slots/assess.rs)", () => {
  const tone = (over: Partial<Slot>) => alertOf(slot(over))?.tone;
  it("warns under half of the bound and is critical under a quarter", () => {
    expect(tone({})).toBeUndefined();
    expect(tone({ safe_wal_size: 50 * GIB })).toBeUndefined();
    expect(tone({ safe_wal_size: 50 * GIB - 1 })).toBe("warn");
    expect(tone({ safe_wal_size: 25 * GIB })).toBe("warn");
    expect(tone({ safe_wal_size: 25 * GIB - 1 })).toBe("err");
    expect(tone({ safe_wal_size: -1 })).toBe("err");
  });
  it("counts what is kept when the source gives no figure", () => {
    expect(tone({ safe_wal_size: null, retained_wal_bytes: 50 * GIB })).toBeUndefined();
    expect(tone({ safe_wal_size: null, retained_wal_bytes: 60 * GIB })).toBe("warn");
    expect(tone({ safe_wal_size: null, retained_wal_bytes: 200 * GIB })).toBe("err");
  });
  it("counts the time left at the present pace", () => {
    const after = (minutes: number) => tone({ wal_bound: 1, safe_wal_size: minutes * 60 * 1000, wal_rate: 1000 });
    expect(after(120)).toBeUndefined();
    expect(after(119)).toBe("warn");
    expect(after(30)).toBe("warn");
    expect(after(29)).toBe("err");
  });
  it("is critical for a log that is not kept any more", () => {
    expect(tone({ wal_status: "unreserved" })).toBe("err");
    expect(tone({ wal_status: "extended" })).toBeUndefined();
    expect(tone({ wal_status: null })).toBeUndefined();
    expect(alertOf(slot({ wal_status: "lost" }))).toEqual({ kind: "lost", tone: "err" });
  });
  it("without a bound goes by what is kept", () => {
    const kept = (gib: number) => tone({ wal_bound: null, safe_wal_size: null, retained_wal_bytes: gib * GIB });
    expect(kept(10)).toBeUndefined();
    expect(kept(11)).toBe("warn");
    expect(kept(40)).toBe("warn");
    expect(kept(41)).toBe("err");
  });
  it("says nothing without figures", () => {
    expect(tone({ safe_wal_size: null, retained_wal_bytes: null })).toBeUndefined();
  });
});

describe("a slot's row", () => {
  it("says what a healthy slot holds back", () => {
    expect(row({ retained_wal_bytes: 2 * GIB })).toEqual({
      tone: undefined,
      says: ["Being read", "2 GiB of log held back"],
    });
  });
  it("is not healthy and not broken before the first check", () => {
    expect(row({ checked_at: null })).toEqual({ tone: undefined, says: ["Not checked yet"] });
  });
  it("warns when it was not seen for more than three checks, with what was last seen", () => {
    expect(row({ checked_at: "2027-01-01T11:56:31Z" }).tone).toBeUndefined();
    expect(row({ checked_at: "2027-01-01T11:56:30Z", active: false })).toEqual({
      tone: "warn",
      says: ["Last checked 2027-01-01T11:56:30Z", "Nobody reads it", "0 bytes of log held back"],
    });
  });
  it("keeps the worse tone of a slot that is not seen", () => {
    const found = row({ last_check_error: "no route to host", safe_wal_size: GIB, wal_rate: GIB / 600 });
    expect(found.tone).toBe("err");
    expect(found.says[0]).toBe(
      "1 GiB of log left before the server drops what it needs, about 10 minutes at this pace",
    );
    expect(found.says).toContain("The last check failed: no route to host");
  });
  it("says nothing of a reader once the slot is lost", () => {
    expect(row({ wal_status: "lost", active: false }).says).toHaveLength(1);
  });
  it("is lost when the server says so, whatever the figures say", () => {
    const alerts = [{ kind: "lost", severity: "critical", since: null }];
    const LOST = "Lost: its log is gone, so what reads it has missed changes and must start again";
    expect(row({ alerts, retained_wal_bytes: 2 * GIB })).toEqual({ tone: "err", says: [LOST] });
    expect(row({ alerts, safe_wal_size: GIB }).says).toEqual([LOST]);
    expect(row({ alerts, checked_at: null })).toEqual({ tone: "err", says: [LOST] });
    for (const origin of ["watched", "managed"]) {
      const found = row({ origin, state: "lost", alerts: [], wal_status: null, checked_at: null });
      expect(found.tone, origin).toBe("err");
      expect(found.says[0], origin).toBe(LOST);
      expect(found.says, origin).not.toContain("lost");
    }
    const ours = row({ alerts, origin: "managed", state: "active" });
    expect(ours.says[0]).toBe(LOST);
    expect(ours.says).not.toContain("active");
  });
  it("shows the state of a slot that Krishiv made, also one this console does not know", () => {
    expect(row({ origin: "managed", state: "moving" }).says).toContain("moving");
  });
  it("says why Krishiv could not drop a slot, before anything else but its log", () => {
    const lost = (cause: string | null) =>
      row({ origin: "managed", state: "orphaned", orphan_cause: cause, active: null, retained_wal_bytes: null });
    expect(lost("in_use")).toEqual({
      tone: "warn",
      says: ["Krishiv could not drop it: something still reads it. Krishiv tries again"],
    });
    expect(lost("unreachable").says[0]).toContain("the database did not answer");
    expect(lost("check_refused").says[0]).toContain("is not the one it was made in");
    expect(lost("not_ours").says[0]).toContain("was there before");
    expect(lost("moved").says[0]).toBe("Krishiv lost control of it (moved)");
    expect(row({ origin: "managed", state: "orphaned", orphan_cause: "in_use", checked_at: null }).tone).toBe("warn");
  });
  it("adds only the alerts of the server that the figures do not say", () => {
    const alerts = ["room_left", "unseen", "inactive", "not_created", "on_fire"].map((kind) => ({
      kind,
      severity: "warning",
      since: kind === "inactive" ? "2026-12-30" : null,
    }));
    expect(row({ alerts, active: false }).says).toEqual([
      "Nothing has read it since 2026-12-30",
      "No run has made it for a day",
      "The server reports: on_fire",
      "0 bytes of log held back",
    ]);
  });
});

describe("the tables of a script", () => {
  it("reads one on each line, each once, with the case kept", () => {
    expect(readTables(' orders,\n\nsales.Orders\n"my.schema"."a ""b"""\npublic.orders;')).toEqual({
      tables: [
        { schema: "public", table: "orders" },
        { schema: "sales", table: "Orders" },
        { schema: "my.schema", table: 'a "b"' },
      ],
    });
  });
  it("names the line it cannot read", () => {
    for (const bad of ["a.b.c", "two words", '"open', ".orders", "orders."])
      expect(readTables(`orders\n${bad}`).problem, bad).toBe("Line 2 is not the name of a table.");
  });
  it("needs one and takes a thousand", () => {
    const many = (n: number) => Array.from({ length: n }, (_, i) => `t${i}`).join("\n");
    expect(readTables(" \n").problem).toBe("Enter at least one table.");
    expect(readTables(many(1000)).tables).toHaveLength(1000);
    expect(readTables(many(1001)).problem).toBe("Enter at most 1,000 tables.");
  });
});

it("a slot's name is as PostgreSQL takes it", () => {
  expect(["a", "billing_2", "x".repeat(63)].every(slotNameOk)).toBe(true);
  expect(["", "Billing", "a-b", "x".repeat(64)].some(slotNameOk)).toBe(false);
});
