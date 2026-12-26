// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  changeBody,
  ChangedMeanwhile,
  createBody,
  DESCRIPTION_MAX,
  type Draft,
  draftOf,
  isReserved,
  KEY_MAX,
  matching,
  notDeleted,
  overwrites,
  ownerText,
  problems,
  refusal,
  type Tag,
  TooManyValues,
  VALUE_MAX,
  VALUES_MAX,
  valuesOf,
} from "./model";

const TAG = {
  id: "tag_1",
  key: "sensitivity",
  allowed_values: ["public", "personal data"],
  description: "How careful to be",
  owner: { kind: "person", id: "usr_asha", name: "Asha" },
} as Tag;
const draft = (d: Partial<Draft> = {}): Draft => ({ ...draftOf(), key: "team", ...d });
const refused = (status: number, code: string) =>
  new ApiError(status, { code, message: "the server's words", request_id: "req_1" } as never);

describe("problems", () => {
  it("takes a key alone, and the longest of everything", () => {
    expect(problems(draft())).toEqual({});
    const values = Array.from({ length: VALUES_MAX }, (_, i) => `${i}`.padEnd(VALUE_MAX, "é")).join("\n");
    const longest = { key: "😀".repeat(KEY_MAX), values, description: "é".repeat(DESCRIPTION_MAX) };
    expect(problems(longest)).toEqual({});
  });
  it.each(["", "  ", "a=b", "a/b", "a\tb", "a\u0085b", "k".repeat(KEY_MAX + 1)])("refuses the key %j", (key) => {
    expect(problems(draft({ key }))).toHaveProperty("key");
  });
  it("does not check the key of a tag that is there: it cannot be changed", () => {
    expect(problems(draft({ key: "" }), TAG)).toEqual({});
  });
  it("names the value that is too long, or there twice", () => {
    expect(problems(draft({ values: "a\nb\n a " })).values).toContain("a is in the list twice");
    expect(problems(draft({ values: "x".repeat(VALUE_MAX + 1) })).values).toContain("starts with xxxx");
    expect(problems(draft({ values: "a\nA" }))).toEqual({});
    const many = Array.from({ length: VALUES_MAX + 1 }, (_, i) => i).join("\n");
    expect(problems(draft({ values: many }))).toHaveProperty("values");
  });
  it("refuses a long description", () => {
    expect(problems(draft({ description: "d".repeat(DESCRIPTION_MAX + 1) }))).toHaveProperty("description");
  });
});

it("keeps the keys of the server's own tags apart", () => {
  for (const key of ["krishiv.certification", " KRISHIV.team "]) {
    expect(isReserved(key)).toBe(true);
    expect(problems(draft({ key })).key).toContain("reserved");
  }
  for (const key of ["krishiv", "krishivs.team", "team.krishiv."]) expect(problems(draft({ key }))).toEqual({});
});

describe("what is sent", () => {
  it("reads one value a line, without empty lines and outer spaces", () => {
    expect(valuesOf(" a \r\n\n b c \n")).toEqual(["a", "b c"]);
  });
  it("leaves out what was not given", () => {
    expect(createBody(draft({ key: " team " }))).toEqual({ key: "team" });
    expect(createBody(draft({ values: "a\nb", description: " d " }))).toEqual({
      key: "team",
      allowed_values: ["a", "b"],
      description: "d",
    });
  });
  it("sends only the field that was changed, and an empty text to remove a description", () => {
    const d = draftOf(TAG);
    expect(changeBody(d, TAG)).toBeUndefined();
    expect(changeBody({ ...d, description: " " }, TAG)).toEqual({ description: "" });
    expect(changeBody({ ...d, values: "public" }, TAG)).toEqual({ allowed_values: ["public"] });
    expect(changeBody({ ...d, values: "" }, TAG)).toEqual({ allowed_values: [] });
  });
  it("keeps what someone else did to the values since the form was opened", () => {
    const now = (...allowed_values: string[]) => ({ ...TAG, allowed_values });
    const d = draftOf(TAG);
    const added = { ...d, values: "public\npersonal data\ninternal" };
    expect(changeBody(added, TAG, now("public", "personal data", "secret"))).toEqual({
      allowed_values: ["public", "personal data", "secret", "internal"],
    });
    expect(changeBody(added, TAG, now("public"))).toEqual({ allowed_values: ["public", "internal"] });
    expect(changeBody({ ...d, values: "public" }, TAG, now("public", "personal data", "secret"))).toEqual({
      allowed_values: ["public", "secret"],
    });
    expect(changeBody(added, TAG, now("public", "personal data", "internal"))).toBeUndefined();
    expect(changeBody({ ...d, description: "x" }, TAG, now("public"))).toEqual({ description: "x" });
  });
  it("does not replace a description this person has not seen", () => {
    const theirs = { ...TAG, description: "theirs" };
    expect(overwrites({ description: "mine" }, TAG, theirs)).toBe(true);
    expect(overwrites({ description: "" }, { ...TAG, description: undefined }, theirs)).toBe(true);
    expect(overwrites({ description: "mine" }, theirs, theirs)).toBe(false);
    expect(overwrites({ description: "theirs" }, TAG, theirs)).toBe(false);
    expect(overwrites({ allowed_values: [] }, TAG, theirs)).toBe(false);
  });
  it("leaves stored text with outer spaces as it is until it is changed", () => {
    const spaced = { ...TAG, allowed_values: [" a", "a"], description: " careful " };
    const d = draftOf(spaced);
    expect(problems(d, spaced)).toEqual({});
    expect(changeBody(d, spaced)).toBeUndefined();
    expect(changeBody({ ...d, values: `${d.values}\n b ` }, spaced)).toEqual({ allowed_values: [" a", "a", "b"] });
  });
  it("sends nothing when others' values and these are more than a tag can have", () => {
    const many = Array.from({ length: VALUES_MAX - 1 }, (_, i) => `v${i}`);
    const opened = { ...TAG, allowed_values: many };
    const d = { ...draftOf(opened), values: [...many, "mine"].join("\n") };
    expect(problems(d, opened)).toEqual({});
    const now = { ...opened, allowed_values: [...many, "theirs"] };
    expect(() => changeBody(d, opened, now)).toThrow(TooManyValues);
    expect(refusal(new TooManyValues(), false, "team")).toContain("Nothing was saved");
  });
});

describe("refusals", () => {
  it("says what the server refused", () => {
    expect(refusal(refused(409, "KRISHIV_TAG_EXISTS"), true, "team")).toContain("already has a tag team");
    expect(refusal(refused(409, "KRISHIV_TAG_VALUE_IN_USE"), false, "team")).toContain("still on some data");
    // The same code answers a value taken out and the first values of a tag that is assigned without one.
    expect(refusal(refused(409, "KRISHIV_TAG_VALUE_IN_USE"), false, "team")).not.toContain("took out");
    expect(refusal(refused(403, "x"), true, "team")).toContain("may not create tags");
    expect(refusal(refused(403, "x"), false, "team")).toContain("Only the owner of team");
    expect(refusal(refused(404, "x"), false, "team")).toContain("does not exist any more");
    expect(refusal(refused(422, "x"), true, "team")).toContain("the server's words");
  });
  it("says that someone else changed the tag, and that nothing was saved", () => {
    for (const error of [new ChangedMeanwhile(), refused(412, "x")]) {
      expect(refusal(error, false, "team")).toMatch(/^Nothing was saved, because someone else changed the tag team/);
    }
  });
  it("does not say a lost answer changed nothing", () => {
    for (const error of [new TypeError("network"), refused(502, "x")]) {
      expect(refusal(error, true, "team")).toContain("may or may not be saved");
      expect(notDeleted(error, "team")).toContain("may or may not be deleted");
    }
    expect(notDeleted(refused(403, "x"), "team")).toContain("Only the owner of team");
    expect(notDeleted(refused(409, "x"), "team")).toContain("the server's words");
  });
});

it("names the owner, or gives the id of one without a name", () => {
  expect(ownerText(TAG)).toBe("Asha");
  expect(ownerText({ owner: { kind: "team", id: "team_1" } })).toBe("team_1");
});

it("finds a tag by its key, a value or its description", () => {
  for (const word of ["SENS", "personal", " careful "]) expect(matching([TAG], word)).toEqual([TAG]);
  expect(matching([TAG], "zzz")).toEqual([]);
});
