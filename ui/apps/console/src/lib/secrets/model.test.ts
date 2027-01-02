// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { GIT_SERVED } from "#lib/notebooks/served.ts";
import {
  choices,
  COMMENT_MAX,
  commentProblem,
  createBody,
  type Draft,
  draftOf,
  hostProblem,
  KINDS,
  matching,
  notDeleted,
  problems,
  refusal,
  rotateBody,
  type Secret,
  useText,
  VALUE_MAX,
} from "./model";

const SECRET = {
  id: "sec_1",
  schema_id: "sch_sales",
  name: "git_token",
  full_name: "main.sales.git_token",
  kind: "git_credential",
  host: "github.com",
  owner: "usr_asha",
  comment: "For the sales repo",
  version: 3,
} as Secret;
const draft = (d: Partial<Draft> = {}): Draft => ({
  ...draftOf(),
  catalog: "cat_main",
  schema: "sch_sales",
  name: "pg_password",
  value: "hunter2",
  ...d,
});
const api = (status: number, code = "KRISHIV_X") =>
  new ApiError(status, { code, class: "x", message: "no room", support_id: "s" } as never);

describe("the form", () => {
  it("starts a replace from the secret, with no value and no comment", () => {
    expect(draftOf(SECRET)).toMatchObject({ kind: "git_credential", host: "github.com", value: "", comment: "" });
  });

  it("names each thing missing from a new secret, the schema only once a catalog is chosen", () => {
    expect(Object.keys(problems(draftOf(), true)).sort()).toEqual(["catalog", "name", "value"]);
    expect(Object.keys(problems(draft({ schema: "" }), true))).toEqual(["schema"]);
    expect(problems(draft(), true)).toEqual({});
    expect(problems(draft({ name: "sales.pg" }), true).name).toMatch(/one part/);
  });

  it("asks a replace for its value and host only", () => {
    expect(Object.keys(problems(draftOf(SECRET), false))).toEqual(["value"]);
    expect(Object.keys(problems({ ...draftOf(SECRET), host: "", value: "x" }, false))).toEqual(["host"]);
  });

  it("counts the value in bytes and takes spaces as a value", () => {
    expect(problems(draft({ value: "a".repeat(VALUE_MAX) }), true)).toEqual({});
    expect(problems(draft({ value: "é".repeat(VALUE_MAX / 2 + 1) }), true).value).toMatch(/64 KiB/);
    expect(problems(draft({ value: " " }), true)).toEqual({});
  });

  it("takes a host with a port, and no URL, path or user", () => {
    expect(hostProblem(" git.example.com:8443 ")).toBeUndefined();
    for (const bad of ["", "https://github.com", "github.com/acme", "me@github.com", "a b"])
      expect(hostProblem(bad), bad).toBeTruthy();
  });

  it("counts a comment in characters", () => {
    expect(commentProblem("😀".repeat(COMMENT_MAX))).toBeUndefined();
    expect(commentProblem("a".repeat(COMMENT_MAX + 1))).toBeTruthy();
  });
});

describe("the kinds the form offers", () => {
  it("hold a Git sign-in only where Git works, or for a secret that is one already", () => {
    expect(choices()).toEqual(GIT_SERVED ? KINDS : ["generic"]);
    expect(choices(SECRET)).toEqual(KINDS);
  });
});

describe("what is sent", () => {
  it("is the value exactly as typed, and a host only for a Git sign-in", () => {
    expect(createBody(draft({ value: " a\nb ", host: "left.over", comment: " " }))).toEqual({
      schema_id: "sch_sales",
      name: "pg_password",
      kind: "generic",
      value: " a\nb ",
    });
    expect(rotateBody({ ...draftOf(SECRET), value: "new", host: " github.com " })).toEqual({
      value: "new",
      kind: "git_credential",
      host: "github.com",
    });
  });

  it("leaves out a kind this console does not know, until the person chooses one", () => {
    const d = { ...draftOf({ ...SECRET, kind: "oauth" as Secret["kind"], host: null }), value: "new" };
    expect(rotateBody(d)).toEqual({ value: "new" });
    expect(rotateBody({ ...d, kind: "generic" })).toEqual({ value: "new", kind: "generic" });
  });
});

describe("a refusal", () => {
  const text = (e: unknown, doing: "create" | "replace" | "comment") => refusal(e, doing, "pg").text;

  it("says who can help when the person may not, and the server's words for a quota", () => {
    expect(text(api(403), "create")).toMatch(/may not create secrets/);
    expect(text(api(403), "replace")).toMatch(/Only the owner of pg/);
    expect(text(api(403, "KRISHIV_QUOTA_EXCEEDED"), "create")).toBe("Nothing was saved. no room");
  });

  it("does not claim that nothing was saved when the answer to a value is lost", () => {
    for (const e of [new TypeError("Failed to fetch"), api(502)])
      for (const doing of ["create", "replace", "comment"] as const)
        expect(text(e, doing)).toMatch(/may or may not be saved/);
    expect(text(api(502), "comment")).toMatch(/the comment may or may not be saved/);
  });

  it("tells a taken name, a lost object and an older version apart", () => {
    expect(text(api(409), "create")).toMatch(/already has something named pg/);
    expect(text(api(404), "create")).toMatch(/schema does not exist/);
    expect(text(api(404), "replace")).toMatch(/secret pg does not exist/);
    expect(refusal(api(412), "comment", "pg").stale).toBe(true);
    expect(refusal(api(400), "comment", "pg").stale).toBe(false);
  });

  it("of a delete says why", () => {
    expect(notDeleted(api(412), "pg")).toMatch(/not deleted/);
    expect(notDeleted(api(404), "pg")).toMatch(/no longer exists, or you can no longer see it/);
    expect(notDeleted(api(403), "pg")).toMatch(/Only the owner/);
    expect(notDeleted(api(400), "pg")).toBe("pg was not deleted. no room");
    for (const e of [new TypeError("Failed to fetch"), api(502)])
      expect(notDeleted(e, "pg")).toMatch(/pg may or may not be deleted/);
  });
});

describe("the list", () => {
  it("says what a secret is for, also for a kind this console does not know", () => {
    expect(useText(SECRET)).toBe("Git, on github.com");
    expect(useText({ kind: "generic", host: null })).toBe("Queries and jobs");
    expect(useText({ kind: "oauth" as Secret["kind"], host: null })).toBe("Other (oauth)");
  });

  it("is searched by the full name, whatever the case", () => {
    expect(matching([SECRET], " SALES.git ")).toEqual([SECRET]);
    expect(matching([SECRET], "repo")).toEqual([]);
  });
});
