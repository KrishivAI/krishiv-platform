// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { deployBody } from "./model.ts";
import { confirmations, publicationText, slotKey, slotsAtStake, type PlannedSlot } from "./slots.ts";

const create: PlannedSlot = {
  action: "create",
  connection_id: "con_shop",
  slot_name: "krishiv_01",
  publication: "krishiv_pub",
  publication_mode: "provided",
  server: "db.shop:5432",
  database: "shop",
  tables: ["public.orders"],
  wal_limit_bytes: 1024,
};
const drop: PlannedSlot = { ...create, action: "drop", connection_id: "con_old", tables: [], wal_limit_bytes: null };

describe("the slots of a deploy", () => {
  it("are confirmed one by one, also when they share a name", () => {
    expect(confirmations([create, drop], {})).toEqual([]);
    expect(confirmations([create, drop], { [slotKey(drop)]: true, [slotKey(create)]: false })).toEqual([
      {
        action: "drop",
        connection_id: "con_old",
        slot_name: "krishiv_01",
        publication: "krishiv_pub",
        server: "db.shop:5432",
        database: "shop",
      },
    ]);
  });

  it("are confirmed anew when a new check changes anything that was said of them", () => {
    const ticked = { [slotKey(create)]: true };
    expect(confirmations([{ ...create }], ticked)).toHaveLength(1);
    for (const other of [
      { publication: "other_pub" },
      { publication_mode: "managed" as const },
      { server: "db2.shop:5432" },
      { database: "shop_2" },
      { wal_limit_bytes: null },
      { tables: ["public.orders", "public.lines"] },
    ])
      expect(confirmations([{ ...create, ...other }], ticked), JSON.stringify(other)).toEqual([]);
  });

  it("say what happens to the publication, and nothing where one that Krishiv did not make stays", () => {
    const managed = { publication_mode: "managed" as const };
    expect(publicationText(create)).toBe("It uses the publication krishiv_pub, which is there already.");
    expect(publicationText({ ...create, ...managed })).toBe("Krishiv makes the publication krishiv_pub too.");
    expect(publicationText({ ...drop, ...managed })).toBe("Krishiv drops its publication krishiv_pub too.");
    expect(publicationText(drop)).toBeUndefined();
  });

  it("go with the deploy only when they are ticked", () => {
    const plan = { version: 1, fingerprint: "f1", datasets: [], slots: [create] };
    expect(deployBody(plan, {}, false, {})).toEqual({ fingerprint: "f1" });
    expect(deployBody(plan, {}, false, { [slotKey(create)]: true })).toEqual({
      fingerprint: "f1",
      slot_confirmations: confirmations([create], { [slotKey(create)]: true }),
    });
  });
});

describe("the slots a pause puts at stake", () => {
  const refused = (errorClass: string, details: unknown) =>
    new ApiError(409, { code: "conflict", class: errorClass, message: "No.", details, support_id: "s" } as never);

  it("are read from the refusal, with what is known of each", () => {
    const slots = [
      { slot_name: "krishiv_01", retained_wal_bytes: 5, safe_wal_size: 9, wal_rate: 1, loss_expected_at: "2027-01-01" },
      { slot_name: "krishiv_01", retained_wal_bytes: null, loss_expected_at: null },
      { slot_name: "" },
      "krishiv_02",
    ];
    expect(slotsAtStake(refused("KRISHIV_CDC_CONFIRMATION_REQUIRED", { slots }))).toEqual([
      { name: "krishiv_01", held: 5, lossAt: "2027-01-01" },
      { name: "krishiv_01", held: undefined, lossAt: undefined },
    ]);
  });

  it("are none for any other refusal", () => {
    const slots = [{ slot_name: "krishiv_01" }];
    expect(slotsAtStake(refused("KRISHIV_PIPELINE_RUN_ACTIVE", { slots }))).toEqual([]);
    for (const details of [undefined, null, [], {}, { slots: "krishiv_01" }])
      expect(slotsAtStake(refused("KRISHIV_CDC_CONFIRMATION_REQUIRED", details))).toEqual([]);
    expect(slotsAtStake(new Error("offline"))).toEqual([]);
  });
});
