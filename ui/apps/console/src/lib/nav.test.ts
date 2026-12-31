// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import {
  enrolHref,
  leavesSession,
  loadPart,
  loginHref,
  openingOr,
  openPath,
  ownPath,
  partLoading,
  safeNext,
  sessionEndedHref,
  setOpening,
} from "./nav";

const O = "https://console.acme.test";

describe("safeNext (TA5.4)", () => {
  it("keeps a path of this origin with its query and hash", () => {
    expect(safeNext("/w/acme/sql?tab=2#r", O)).toBe("/w/acme/sql?tab=2#r");
  });
  // eslint-disable-next-line no-script-url -- a hostile `next` value the test expects refused; never navigated to
  it.each(["https://evil.test/x", "//evil.test/x", "/\\evil.test", "javascript:alert(1)", "w/acme", "", null])(
    "refuses %s",
    (next) => expect(safeNext(next, O)).toBeUndefined(),
  );
  // A path that resolves to a protocol-relative one (`//host`) would leave the origin when navigated to.
  it.each(["/.//evil.test/x", "/%2e//evil.test/x", "/a/..//evil.test/x", "/./\\evil.test/x"])(
    "refuses %s, which resolves to another host's address",
    (next) => expect(safeNext(next, O)).toBeUndefined(),
  );
  it("refuses a page before sign-in, so sign-in never loops", () => {
    expect(safeNext("/login?next=/w/a", O)).toBeUndefined();
    expect(safeNext("/setup/abc", O)).toBeUndefined();
  });
  it("keeps /authorize with the client's whole request", () => {
    const next = "/authorize?client_id=c1&redirect_uri=http%3A%2F%2F127.0.0.1%3A4%2Fcb&state=a%26b";
    expect(safeNext(next, O)).toBe(next);
  });
  it("keeps /device, which needs a session", () => {
    expect(safeNext("/device?code=ABCD-EFGH", O)).toBe("/device?code=ABCD-EFGH");
  });
});

describe("sessionEndedHref", () => {
  it("adds the reason after next", () => expect(sessionEndedHref("/w/a")).toBe("/login?next=%2Fw%2Fa&session=ended"));
  it("is the only query for the start page", () => expect(sessionEndedHref("/")).toBe("/login?session=ended"));
  it("asks to reopen the link when there is no password to sign in with", () =>
    expect(sessionEndedHref("/w/a", false)).toBe("/login?next=%2Fw%2Fa&session=reopen"));
});

describe("loginHref", () => {
  it("carries the page in next", () => expect(loginHref("/w/a/sql?x=1")).toBe("/login?next=%2Fw%2Fa%2Fsql%3Fx%3D1"));
  it("drops next for the start page and the pages before sign-in", () => {
    expect(loginHref("/")).toBe("/login");
    expect(loginHref("/login?next=/x")).toBe("/login");
  });
  it("says that the person was signed out, with and without a page to come back to", () => {
    expect(loginHref("/w/a", true)).toBe("/login?next=%2Fw%2Fa&session=out");
    expect(loginHref("/", true)).toBe("/login?session=out");
  });
});

describe("leavesSession", () => {
  const to = (id: string | null) => ({ route: { id } });
  it("is true for the pages before sign-in", () => {
    expect(leavesSession(to("/(public)/login"))).toBe(true);
    expect(leavesSession(to("/(public)/enrol"))).toBe(true);
  });
  it("is false for the console's pages, for an unknown one and for a page that is closed", () => {
    expect(leavesSession(to("/(app)/w/[ws]/jobs"))).toBe(false);
    expect(leavesSession(to(null))).toBe(false);
    expect(leavesSession(null)).toBe(false);
  });
});

describe("enrolHref", () => {
  it("carries the page in next", () => expect(enrolHref("/w/a?x=1")).toBe("/enrol?next=%2Fw%2Fa%3Fx%3D1"));
  it("drops `/` and the pages before sign-in", () => {
    expect(enrolHref("/")).toBe("/enrol");
    expect(enrolHref("/login?next=/w/a")).toBe("/enrol");
  });
  it("is itself a page before sign-in, never a `next`", () => {
    expect(safeNext("/enrol?next=%2Fw%2Fa", O)).toBeUndefined();
  });
});

describe("ownPath", () => {
  it("keeps a console path as it resolves", () => {
    expect(ownPath("/w/a/../b/sql?x=1#h", O)).toBe("/w/b/sql?x=1#h");
  });
  it.each(["//evil.test/x", "/.//evil.test/x", "/a/..//evil.test", "/\\evil.test", "https://evil.test/", "w/a"])(
    "refuses %s",
    (path) => expect(ownPath(path, O)).toBeUndefined(),
  );
});

describe("openPath", () => {
  it("navigates in the app when the path has a route", async () => {
    const go = vi.fn(async () => {});
    const load = vi.fn();
    await openPath("/w/a/sql", go, load);
    expect(go).toHaveBeenCalledWith("/w/a/sql");
    expect(load).not.toHaveBeenCalled();
  });
  it("loads a path this build has no route for from the server", async () => {
    const load = vi.fn();
    await openPath(
      "/w/a/jobs",
      async () => {
        throw new Error("https://svelte.dev/e/kit/navigation_route_missing");
      },
      load,
    );
    expect(load).toHaveBeenCalledWith("/w/a/jobs");
  });
  it("leaves any other failure to the caller", async () => {
    const load = vi.fn();
    await expect(
      openPath(
        "/w/a/sql",
        async () => {
          throw new Error("boom");
        },
        load,
      ),
    ).rejects.toThrow("boom");
    expect(load).not.toHaveBeenCalled();
  });
});

describe("neededFor", () => {
  it("is the page being opened, and nothing once a page is open", async () => {
    vi.resetModules();
    const nav = await import("./nav.ts");
    expect(nav.neededFor("/w/a")).toBe("/w/a");
    nav.setOpening("/login");
    expect(nav.neededFor("/w/a")).toBe("/login");
    nav.setOpening(undefined);
    expect(nav.neededFor("/w/a")).toBeUndefined();
  });
});

describe("openingOr", () => {
  it("is the address being opened during a navigation, the current page otherwise", () => {
    expect(openingOr("/w/a")).toBe("/w/a");
    setOpening("/login");
    expect(openingOr("/w/a")).toBe("/login");
    setOpening(undefined);
    expect(openingOr("/w/a")).toBe("/w/a");
  });
});

describe("loadPart", () => {
  it("is loading until the part answers or fails, and passes both on", async () => {
    const ok = loadPart(async () => {
      await Promise.resolve();
      return "part";
    });
    expect(partLoading()).toBe(true);
    expect(await ok).toBe("part");
    expect(partLoading()).toBe(false);
    await expect(loadPart(() => Promise.reject(new Error("gone")))).rejects.toThrow("gone");
    expect(partLoading()).toBe(false);
  });
});
