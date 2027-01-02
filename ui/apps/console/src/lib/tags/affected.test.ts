// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import { affectedBy } from "./affected.ts";
import { assignRefusal, removeRefusal } from "./assign.ts";
import { Unasked } from "./model.ts";
import { createRefusal } from "./policies.ts";

const change = { change: "unassign", object: "table/tbl_1" } as const;
const none = { count: 0, views: [], uncovered_count: 0, uncovered: [], credentials_valid_seconds: 900 };
const answers = (data: unknown) => vi.spyOn(api, "POST").mockResolvedValue({ data, response: new Response() } as never);
const fails = (error: unknown) => vi.spyOn(api, "POST").mockRejectedValue(error);
const refused = (status: number) => new ApiError(status, { code: "x", message: "no", request_id: "r" } as never);

describe("what a change of a tag would block", () => {
  afterEach(() => vi.restoreAllMocks());
  it("is nothing to show where no view and no table is counted", async () => {
    answers(none);
    expect(await affectedBy("ws", "tag", change)).toBeUndefined();
  });
  it("is shown for a view that may not be named, and for a table that is not covered", async () => {
    answers({ ...none, count: 1 });
    expect(await affectedBy("ws", "tag", change)).toMatchObject({ count: 1 });
    answers({ ...none, uncovered_count: 1 });
    expect(await affectedBy("ws", "tag", change)).toMatchObject({ uncovered_count: 1 });
  });
  it("passes a refusal on as the change's own", async () => {
    const error = refused(403);
    fails(error);
    await expect(affectedBy("ws", "tag", change)).rejects.toBe(error);
  });
  it("says that nothing was changed where the answer was lost", async () => {
    for (const error of [new TypeError("network"), refused(502)]) {
      fails(error);
      const thrown: unknown = await affectedBy("ws", "tag", change).catch((e: unknown) => e);
      expect(thrown).toBeInstanceOf(Unasked);
      for (const said of [
        createRefusal(thrown, "key"),
        assignRefusal(thrown, "key", "place"),
        removeRefusal(thrown, "key", "place"),
      ])
        expect(said).toContain("nothing was changed");
    }
  });
});
