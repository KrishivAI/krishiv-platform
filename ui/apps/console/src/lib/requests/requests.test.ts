// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { askedLevel, requestLevels, VERBS_OF } from "#lib/share/levels.ts";
import { isNewer, pageWaits, newest, waiting, waitingCount } from "./list.ts";
import { lengthOf, type AccessRequest } from "./queries.ts";
import { offerOf, readOffer, REQUESTABLE } from "./offer.ts";
import { ACCESS_REQUESTS_SERVED } from "./served.ts";

const AT = {
  object: "notebook/nb_1",
  name: "fleet-health",
  owner: { kind: "person", id: "usr_1", name: "Priya Shah" },
};
const refused = (status: number, details: unknown) =>
  new ApiError(status, { code: "not_found", message: "", details } as never);

describe("a refused open", () => {
  it("may be asked for when the server names the item and its owner", () => {
    const offer = { object: "notebook/nb_1", name: "fleet-health", owner: "Priya Shah" };
    expect(readOffer(refused(403, { access_request: AT }))).toEqual(offer);
    expect(readOffer(refused(403, { access_request: { ...AT, owner: { id: "usr_1" } } }))?.owner).toBe("usr_1");
  });

  it("is shown as one only once the request routes are served", () => {
    const error = refused(403, { access_request: AT });
    expect(offerOf(error)).toEqual(ACCESS_REQUESTS_SERVED ? readOffer(error) : undefined);
  });

  it("stays a refusal with anything else", () => {
    for (const at of [undefined, null, "x", [], {}, { ...AT, name: "" }, { ...AT, name: 1 }, { ...AT, owner: null }])
      expect(readOffer(refused(403, { access_request: at })), JSON.stringify(at)).toBeUndefined();
    // Nothing to ask for on these, or a kind this console does not know.
    for (const object of ["compute/cmp_1", "secret/sec_1", "something_new/x", "notebook", "files", "notebook/", "/x"])
      expect(readOffer(refused(403, { access_request: { ...AT, object } })), object).toBeUndefined();
    expect(readOffer(refused(403, [{ field: "x", problem: "y" }]))).toBeUndefined();
    expect(readOffer(refused(403, undefined))).toBeUndefined();
    // A 404 must not tell a hidden item from none at all.
    expect(readOffer(refused(404, { access_request: AT }))).toBeUndefined();
    expect(readOffer(refused(500, { access_request: AT }))).toBeUndefined();
    expect(readOffer(new Error("offline"))).toBeUndefined();
    expect(readOffer(undefined)).toBeUndefined();
  });
});

describe("a request", () => {
  it("asks for a level the kind has, never to manage", () => {
    expect(requestLevels("notebook/nb_1")).toEqual(["view", "run", "edit"]);
    expect(requestLevels("dashboard/dash_1")).toEqual(["view", "edit"]);
    expect(requestLevels("tag/tag_1")).toEqual(["use", "view", "edit"]);
    expect(requestLevels("compute/cmp_1")).toEqual([]);
    expect(requestLevels("schema/sch_1")).toEqual([]);
    expect(requestLevels("secret/sec_1")).toEqual([]);
  });

  it("is offered for exactly the kinds that have such a level", () => {
    const kinds = Object.keys(VERBS_OF).filter((kind) => requestLevels(`${kind}/x`).length > 0);
    expect([...REQUESTABLE].sort()).toEqual(kinds.sort());
  });

  it("is read as a level only when it asks for exactly that", () => {
    expect(askedLevel("notebook/nb_1", ["RUN", "READ"])).toBe("run");
    expect(askedLevel("compute/cmp_1", ["RUN"])).toBe("use");
    expect(askedLevel("notebook/nb_1", ["READ", "SOMETHING_NEW"])).toBeUndefined();
    expect(askedLevel("dashboard/dash_1", ["WRITE"])).toBeUndefined();
    expect(askedLevel("something_new/x", ["READ"])).toBeUndefined();
  });

  it("counts an emoji as one character", () => {
    expect(lengthOf("né 🚲")).toBe(4);
  });
});

describe("the requests that wait for an answer", () => {
  const request = (id: string, by: string, state = "open", created_at = "2026-11-20T09:00:00Z") =>
    ({ id, state, created_at, requester: { kind: "person", id: by, name: by } }) as AccessRequest;
  const items = [request("a", "ravi"), request("b", "me"), request("c", "ravi", "approved"), request("d", "asha")];

  it("are the open ones of other people", () => {
    expect(waiting(items, "me").map((r) => r.id)).toEqual(["a", "d"]);
  });

  it("are counted once every page is read, and as at least so many when the server cut the list short", () => {
    expect(waitingCount([{ items }], true, "me")).toBeUndefined();
    expect(waitingCount([{ items }, { items: [request("e", "ravi")] }], false, "me")).toBe(3);
    expect(waitingCount([{ items, truncated: true }], false, "me")).toBe("2+");
    expect(waitingCount([{ items: [], truncated: true }], false, "me")).toBe(0);
    expect(waitingCount([], false, "me")).toBe(0);
  });

  it("count in the menu as far as the first page goes, and say when there may be more", () => {
    expect(pageWaits({ items }, "me")).toEqual({ count: 2, more: false });
    expect(pageWaits({ items, next_page_token: "p2" }, "me")).toEqual({ count: 2, more: true });
    expect(pageWaits({ items, truncated: true }, "me")).toEqual({ count: 2, more: true });
    expect(pageWaits({ items: [], truncated: true }, "me")).toEqual({ count: 0, more: true });
  });

  it("are newer only when they came after the ones on screen", () => {
    const later = request("f", "ravi", "open", "2026-11-20T09:00:01Z");
    expect(newest([])).toBe(0);
    expect(newest([later, ...items])).toBe(Date.parse(later.created_at));
    expect(isNewer(later, newest(items))).toBe(true);
    expect(isNewer(items[0]!, newest(items))).toBe(false);
  });
});
