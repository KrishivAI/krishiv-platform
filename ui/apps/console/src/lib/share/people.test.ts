// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { Grant } from "#lib/access/model.ts";
import { direct, inherited, shares, type Shared } from "./people.ts";

const now = Date.parse("2026-12-01T00:00:00Z");
const ref = (id: string) => ({ kind: "person" as const, id, name: id.toUpperCase() });
const grant = (id: string, verb: string, more: Partial<Grant> = {}): Grant =>
  ({ grantee: ref(id), verb, kind: "", source: "direct", ...more }) as Grant;

describe("people", () => {
  it("makes one row of a person's verbs, without the owner and without what ended", () => {
    const rows = direct(
      "job/j1",
      [
        grant("owner", "MANAGE"),
        grant("ann", "READ"),
        grant("bob", "READ"),
        grant("ann", "RUN"),
        grant("bob", "RUN", { expires_at: "2026-11-30T00:00:00Z" }),
        grant("cy", "READ", { source: { inherited_from: "schema/s" } }),
      ],
      "owner",
      now,
    );
    expect(rows.map((r) => [r.who.id, r.level])).toEqual([
      ["ann", "run"],
      ["bob", "view"],
    ]);
  });

  it("shows the first end, and none beside MANAGE", () => {
    const early = "2026-12-05T00:00:00Z";
    const late = "2026-12-09T00:00:00Z";
    const [ann, bob] = direct(
      "job/j1",
      [
        grant("ann", "READ", { expires_at: late }),
        grant("ann", "RUN", { expires_at: early }),
        grant("bob", "READ", { expires_at: early }),
        grant("bob", "MANAGE"),
      ],
      undefined,
      now,
    );
    expect(ann?.until).toBe(early);
    expect(bob?.until).toBeUndefined();
    expect(bob?.level).toBe("manage");
  });

  it("keeps the kinds a person may create apart from the level", () => {
    const [ann] = direct("schema/s", [grant("ann", "CREATE", { kind: "table" }), grant("ann", "USE")], undefined, now);
    expect(ann).toMatchObject({ level: "use", creates: ["table"], verbs: ["USE"] });
  });

  it("keeps each source of inherited access on its own row", () => {
    const from = { inherited_from: "schema/s" };
    const rows = inherited(
      "table/t",
      [
        grant("ann", "READ", { source: from }),
        grant("ann", "WRITE", { source: from }),
        grant("ann", "MANAGE", { source: { role: "admin" } }),
        grant("ann", "READ"),
      ],
      now,
    );
    expect(rows.map((r) => [r.level, r.from])).toEqual([
      ["edit", from],
      ["manage", { role: "admin" }],
    ]);
  });

  it("groups the shared rows by object, grantee and giver", () => {
    const row = (id: string, object: string, verb: string, at: string, more: Partial<Shared> = {}): Shared =>
      ({
        id,
        object,
        name: object,
        verb,
        kind: "",
        grantee: ref("me"),
        granted_by: ref("ann"),
        granted_at: at,
        ...more,
      }) as Shared;
    const rows = shares(
      [
        row("1", "table/t", "READ", "2026-11-01T00:00:00Z"),
        row("2", "table/u", "READ", "2026-11-02T00:00:00Z"),
        row("3", "table/t", "WRITE", "2026-11-03T00:00:00Z"),
        row("4", "table/t", "READ", "2026-11-04T00:00:00Z", { grantee: ref("team") }),
        row("5", "table/t", "READ", "2026-11-05T00:00:00Z", { granted_by: ref("bob") }),
        row("6", "table/v", "READ", "2026-11-06T00:00:00Z", { expires_at: "2026-11-30T00:00:00Z" }),
      ],
      now,
    );
    expect(rows.map((r) => [r.id, r.object, r.level, r.at])).toEqual([
      ["1", "table/t", "edit", "2026-11-03T00:00:00Z"],
      ["2", "table/u", "view", "2026-11-02T00:00:00Z"],
      ["4", "table/t", "view", "2026-11-04T00:00:00Z"],
      ["5", "table/t", "view", "2026-11-05T00:00:00Z"],
    ]);
  });
});
