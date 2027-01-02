// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import { joinSteps, joinStepWord, lineOf, parseLines, splitFields } from "./adding";
import {
  ADD_ROLE_DEFAULT,
  addRoleWord,
  filterPeople,
  kindWord,
  nameProblem,
  newOwners,
  lastSignIn,
  type Person,
  notMemberOf,
  refusal,
  stateTone,
  stateWord,
  workspaceRoles,
} from "./model";
import { inBoth, placesOf, placesQuery } from "#lib/people/places.ts";

const person = (name: string, email: string, state: string): Person =>
  ({
    id: `usr_${name.toLowerCase().replace(/\W/g, "")}`,
    name,
    email,
    state,
    needs_reset: false,
    version: 1,
    created_at: "2026-11-01T09:00:00Z",
    teams: [],
    workspaces: [],
  }) as Person;

const PEOPLE = [
  person("Dana Ito", "dana.ito@acme.com", "active"),
  person("Meera Kapoor", "meera.kapoor@acme.com", "pending"),
  person("Lena Fischer", "lena.fischer@acme.com", "deactivated"),
  person("Priya Shah", "priya.shah@acme.com", "active"),
];

describe("stateWord and stateTone", () => {
  it("says Invited, Active and Suspended, and a word it does not know as the server wrote it", () => {
    expect(["pending", "active", "deactivated", "merged"].map(stateWord)).toEqual([
      "Invited",
      "Active",
      "Suspended",
      "merged",
    ]);
    expect(["pending", "active", "deactivated", "merged"].map(stateTone)).toEqual(["info", "ok", "warn", "plain"]);
  });
});

describe("filterPeople", () => {
  const found = (search: string) => filterPeople(PEOPLE, search).map((p) => p.name);
  it("finds the text in the name, the email or the state, in any case", () => {
    expect(found(" ")).toHaveLength(4);
    expect(found("  KAPOOR ")).toEqual(["Meera Kapoor"]);
    expect(found("lena.f")).toEqual(["Lena Fischer"]);
    expect(found("suspended")).toEqual(["Lena Fischer"]);
    expect(found("invit")).toEqual(["Meera Kapoor"]);
    // The state a row does not say finds nobody.
    expect(found("active")).toEqual([]);
  });
});

describe("splitFields", () => {
  it("splits at commas, semicolons and tabs outside quotes, and keeps a doubled quote", () => {
    expect(splitFields(' "Shah, Priya" ;a@x.io\t"say ""hi"""')).toEqual(["Shah, Priya", "a@x.io", 'say "hi"']);
  });
});

describe("parseLines", () => {
  it("reads Name <email>, CSV rows either way round, and a bare email named by its local part", () => {
    const text = [
      "Meera Kapoor <meera.kapoor@acme.com>",
      '"Shah, Priya", priya.shah@acme.com',
      "lena.fischer@acme.com; Lena Fischer",
      "",
      "  sam@acme.com  ",
    ].join("\n");
    expect(parseLines(text)).toEqual({
      people: [
        { name: "Meera Kapoor", email: "meera.kapoor@acme.com" },
        { name: "Shah, Priya", email: "priya.shah@acme.com" },
        { name: "Lena Fischer", email: "lena.fischer@acme.com" },
        { name: "sam", email: "sam@acme.com" },
      ],
      errors: [],
    });
  });

  it("skips a CSV header and an address given twice, in any case", () => {
    expect(parseLines("name,email\nA <a@x.io>\nA again, A@X.IO\r\nemail;name")).toEqual({
      people: [{ name: "A", email: "a@x.io" }],
      errors: [],
    });
  });

  it("names each line without one valid address, by its number", () => {
    expect(parseLines("Meera Kapoor\n\nnot@domain\na@x.io, b@x.io, Ann Lee").errors).toEqual([
      { line: 1, text: "Meera Kapoor", reason: "no email address" },
      { line: 3, text: "not@domain", reason: '"not@domain" is not an email address' },
      { line: 4, text: "a@x.io, b@x.io, Ann Lee", reason: "more than one email address" },
    ]);
  });

  it("takes several people on one line, and names only the one that is wrong", () => {
    expect(parseLines("a@x.io, B Lee <b@x.io>; c@x")).toEqual({
      people: [
        { name: "a", email: "a@x.io" },
        { name: "B Lee", email: "b@x.io" },
      ],
      errors: [{ line: 1, text: "c@x", reason: '"c@x" is not an email address' }],
    });
  });

  it("refuses two angled addresses without a comma, and keeps a name with an @ between words", () => {
    expect(parseLines("A <a@x.io> B <b@x.io>")).toEqual({
      people: [],
      errors: [{ line: 1, text: "A <a@x.io> B <b@x.io>", reason: "more than one email address" }],
    });
    expect(parseLines('"Support @ Acme", support@acme.com\nSupport @ Acme <help@acme.com>').people).toEqual([
      { name: "Support @ Acme", email: "support@acme.com" },
      { name: "Support @ Acme", email: "help@acme.com" },
    ]);
  });

  it("reads back the people it is given again, whatever their names hold", () => {
    const named = (name: string, i: number) => ({ name, email: `p${i}@x.io` });
    expect([named("Doe, Jane", 0), named("Jo Lee", 1)].map(lineOf)).toEqual([
      '"Doe, Jane" <p0@x.io>',
      "Jo Lee <p1@x.io>",
    ]);
    const people = ["Doe, Jane", "Roe; Rick", "Tab\tTom", 'Jo "JJ" Lee', '"A" and "B"', "Kim <CEO>", "Ann Lee"].map(
      named,
    );
    expect(parseLines(people.map(lineOf).join(", "))).toEqual({ people, errors: [] });
    for (const one of people) expect(parseLines(lineOf(one))).toEqual({ people: [one], errors: [] });
  });

  it("takes a handle beside one address as part of the name", () => {
    expect(parseLines("@alice, alice@example.com").people).toEqual([{ name: "@alice", email: "alice@example.com" }]);
    for (const quoted of [
      '"@alice", alice@example.com',
      'alice@example.com, "@alice"',
      '"@alice", "alice@example.com"',
    ])
      expect(parseLines(quoted)).toEqual({ people: [{ name: "@alice", email: "alice@example.com" }], errors: [] });
    expect(parseLines('"a@example.com", "b@example.com"').people).toHaveLength(2);
    expect(parseLines('"a@example.com ", " b@example.com"').people.map((p) => p.email)).toEqual([
      "a@example.com",
      "b@example.com",
    ]);
    expect(parseLines("@alice\nalice@, bob@example.com").errors).toEqual([
      { line: 1, text: "@alice", reason: "no email address" },
      { line: 2, text: "alice@", reason: '"alice@" is not an email address' },
    ]);
    expect(parseLines("@alice@example.com").errors).toEqual([
      { line: 1, text: "@alice@example.com", reason: '"@alice@example.com" is not an email address' },
    ]);
  });
});

describe("the row's teams, workspaces and last sign-in", () => {
  const p: Person = {
    ...person("Priya Shah", "priya@acme.com", "active"),
    teams: [
      { id: "team_b", name: "data-eng" },
      { id: "team_a", name: "analytics" },
    ],
    workspaces: [
      { id: "ws_b", name: "samples", role: "viewer" },
      { id: "ws_a", name: "acme-prod", role: "operator" },
    ],
  };

  it("names the teams and the workspaces with the role, by name", () => {
    expect(workspaceRoles(p)).toEqual([
      { id: "ws_a", text: "acme-prod: Operator" },
      { id: "ws_b", text: "samples: Viewer" },
    ]);
    expect(workspaceRoles(person("A", "a@x.io", "active"))).toEqual([]);
  });

  it("without names gives the roles alone, two alike told apart by the workspace's id", () => {
    const same = { ...p, workspaces: p.workspaces.map((w) => ({ ...w, role: "viewer" as const })) };
    expect(workspaceRoles(same, [], false)).toEqual([
      { id: "ws_a", text: "Viewer" },
      { id: "ws_b", text: "Viewer" },
    ]);
  });

  it("adds the workspaces held through a team, the strongest role once and the teams that give it", () => {
    const ws = (id: string, name: string, role: string) => ({ id, name, role });
    const teams = [
      {
        id: "team_b",
        name: "data-eng",
        workspaces: [ws("ws_a", "acme-prod", "viewer"), ws("ws_c", "lab", "operator")],
      },
      { id: "team_a", name: "analytics", workspaces: [ws("ws_b", "samples", "admin"), ws("ws_c", "lab", "operator")] },
      { id: "team_z", name: "other", workspaces: [ws("ws_z", "hidden", "admin")] },
    ];
    expect(workspaceRoles(p, teams)).toEqual([
      { id: "ws_a", text: "acme-prod: Operator" },
      { id: "ws_c", text: "lab: Operator, through analytics, data-eng" },
      { id: "ws_b", text: "samples: Admin, through analytics" },
    ]);
    // An equal role of their own stays theirs.
    expect(workspaceRoles({ ...p, workspaces: [ws("ws_c", "lab", "operator")] }, teams)).toContainEqual({
      id: "ws_c",
      text: "lab: Operator",
    });
    // A short line leaves the teams out.
    expect(workspaceRoles(p, teams, false, false).map((w) => w.text)).toEqual(["Operator", "Operator", "Admin"]);
    // Without names a team's role still says which team gives it.
    expect(workspaceRoles(p, teams, false).map((w) => w.text)).toEqual([
      "Operator",
      "Operator, through analytics, data-eng",
      "Admin, through analytics",
    ]);
  });

  it("says Never, Today, Yesterday or the date", () => {
    const now = new Date(2026, 10, 28, 17, 0);
    const date = new Intl.DateTimeFormat("en-US", { dateStyle: "medium" });
    const at = (d: Date) => lastSignIn({ ...p, last_sign_in_at: d.toISOString() }, now, date);
    expect(lastSignIn(p, now, date)).toBe("Never");
    expect(at(new Date(2026, 10, 28, 0, 5))).toBe("Today");
    expect(at(new Date(2026, 10, 27, 23, 55))).toBe("Yesterday");
    expect(at(new Date(2026, 10, 12, 16, 0))).toBe("Nov 12, 2026");
  });

  it("counts days in the formatter's time zone, not the browser's", () => {
    const date = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeZone: "America/Los_Angeles" });
    const now = new Date("2026-11-28T01:00:00Z");
    const at = (iso: string) => lastSignIn({ ...p, last_sign_in_at: iso }, now, date);
    expect(at("2026-11-27T23:00:00Z")).toBe("Today");
    expect(at("2026-11-27T07:00:00Z")).toBe("Yesterday");
    const tokyo = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeZone: "Asia/Tokyo" });
    expect(lastSignIn({ ...p, last_sign_in_at: "2026-11-27T14:00:00Z" }, now, tokyo)).toBe("Yesterday");
  });
});

describe("refusal", () => {
  const error = (status: number, code: string) =>
    new ApiError(status, { code, message: "m", class: "c", support_id: "s" } as never);

  it("says the server's own refusals in the page's words", () => {
    expect(refusal(error(409, "person_not_pending"), "Meera")).toBe(
      "Meera has already accepted the invitation, so there is nothing to resend.",
    );
    expect(refusal(error(400, "deactivate_self"), "Asha")).toBe(
      "You cannot suspend yourself. Ask another organization admin.",
    );
    expect(refusal(error(409, "last_admin"), "Dana")).toBe(
      "Dana is the organization's last admin. Make someone else an admin first.",
    );
  });

  it("says a refused reset of sign-in: the caller's own, or one the identity provider holds", () => {
    expect(refusal(error(400, "reset_self"), "Asha")).toMatch(/your own sign-in/);
    expect(refusal(error(409, "reset_oidc_only"), "Priya")).toMatch(/^Priya signs in with single sign-on/);
    expect(refusal(error(409, "reset_no_password"), "Priya")).toMatch(/^Priya has no password to keep/);
  });

  it("says why Suspend's new owner was refused, naming the workspaces a 409 lists", () => {
    const notMember = (details: unknown) =>
      new ApiError(409, { code: "reassign_not_member", message: "m", support_id: "s", details } as never);
    const wsName = (id: string) => (id === "ws_1" ? "acme" : undefined);
    expect(refusal(notMember({ workspaces: ["ws_1", "ws_2"] }), "Priya", { target: "Dana", wsName })).toBe(
      "Priya is not suspended. Dana is not a member of acme, ws_2. Add them there, or choose someone else.",
    );
    expect(refusal(notMember({ workspaces: ["ws_1"] }), "Priya", { target: "Dana", wsName })).toBe(
      "Priya is not suspended. Dana is not a member of acme. Add them there, or choose someone else.",
    );
    expect(
      notMemberOf(notMember({ workspaces: [{ id: "ws_2", name: "samples" }, { id: "ws_1" }, 7] }), wsName),
    ).toEqual(["samples", "acme"]);
    expect(refusal(notMember([{ field: "reassign_to", problem: "x" }]), "Priya")).toMatch(
      /^Priya is not suspended. The new owner is not a member of every workspace where Priya owns things/,
    );
    expect(refusal(error(400, "reassign_inactive"), "Priya", { target: "Lena" })).toMatch(
      /^Priya is not suspended. Lena is invited or suspended/,
    );
    expect(refusal(error(400, "reassign_kind"), "Priya")).toMatch(
      /^Priya is not suspended. Only a person can be the new owner/,
    );
    expect(refusal(error(400, "reassign_unknown"), "Priya")).toMatch(/no longer in the organization/);
    expect(refusal(error(400, "reassign_self"), "Priya")).toMatch(/^Choose someone other than Priya/);
  });

  it("leaves any other error to the page", () => {
    expect(refusal(error(409, "conflict"), "Dana")).toBeUndefined();
    expect(refusal(new Error("offline"), "Dana")).toBeUndefined();
  });
});

describe("the person page", () => {
  it("names the owned kinds it knows and shows any other as written", () => {
    expect(kindWord("job")).toBe("Job");
    expect(kindWord("compute")).toBe("Compute");
    expect(kindWord("pipeline")).toBe("pipeline");
  });

  it("offers the other active people as new owners, by name", () => {
    const leaving = PEOPLE[3]?.id ?? "";
    const extra = person("Arun Rao", "arun.rao@acme.com", "active");
    expect(newOwners([...PEOPLE, extra], leaving).map((p) => p.name)).toEqual(["Arun Rao", "Dana Ito"]);
  });

  it("refuses an empty name, spaces included", () => {
    expect(nameProblem("  ")).toBe("Enter a name.");
    expect(nameProblem(" Priya ")).toBeUndefined();
  });
});

describe("Add people's memberships", () => {
  const ws = { id: "ws_1", name: "acme-prod" };
  const teams = [
    { id: "t_1", name: "Analysts" },
    { id: "t_2", name: "Data eng" },
  ];

  it("sends nothing past the add when nothing is chosen", () => {
    expect(joinSteps({ teams: [], role: ADD_ROLE_DEFAULT })).toEqual([]);
  });

  it("joins the teams, then the workspace, then binds its role", () => {
    expect(joinSteps({ teams, workspace: ws, role: "operator" })).toEqual([
      { kind: "team", team: "t_1", name: "Analysts" },
      { kind: "team", team: "t_2", name: "Data eng" },
      { kind: "workspace", ws: "ws_1", name: "acme-prod" },
      { kind: "role", ws: "ws_1", name: "acme-prod", role: "operator" },
    ]);
  });

  it("binds no role for a plain member, and none without a workspace", () => {
    expect(joinSteps({ teams: [], workspace: ws, role: "member" })).toEqual([
      { kind: "workspace", ws: "ws_1", name: "acme-prod" },
    ]);
    expect(joinSteps({ teams: [], role: "admin" })).toEqual([]);
  });

  it("names each step and role in words", () => {
    expect(ADD_ROLE_DEFAULT).toBe("viewer");
    expect(addRoleWord("member")).toBe("Member, no role");
    const [team, joined, role] = joinSteps({ teams: [teams[0]!], workspace: ws, role: "admin" });
    expect(joinStepWord(team!)).toBe("team Analysts");
    expect(joinStepWord(joined!)).toBe("workspace acme-prod");
    expect(joinStepWord(role!)).toBe("role Admin in acme-prod");
  });
});

describe("placesOf", () => {
  const ws = (id: string, name: string, role: string) => ({ id, name, role });
  it("has the workspaces somebody is in, directly or through one of their teams, once each, by name", () => {
    const who = { workspaces: [ws("w1", "sales", "admin"), ws("w3", "ops", "member")], teams: [{ id: "t1" }] };
    const teams = [
      { id: "t1", workspaces: [ws("w2", "default", "viewer"), ws("w1", "sales", "member")] },
      // A team they are not in gives them nothing.
      { id: "t2", workspaces: [ws("w5", "finance", "admin")] },
    ];
    const places = [
      { id: "w2", name: "default" },
      { id: "w3", name: "ops" },
      { id: "w1", name: "sales" },
    ];
    expect(placesOf(who, teams)).toEqual(places);
    expect(inBoth([ws("w1", "sales", "viewer"), ws("w5", "finance", "admin")], places)).toEqual([
      { id: "w1", name: "sales" },
    ]);
  });
});

describe("placesQuery", () => {
  it("reads every page and sorts them by name", async () => {
    const get = vi.spyOn(api, "GET").mockImplementation(((
      _: string,
      { params }: { params: { query: { page_token?: string } } },
    ) =>
      Promise.resolve({
        data: params.query.page_token
          ? { items: [{ id: "w1", name: "acme" }] }
          : { items: [{ id: "w2", name: "sales" }], next_page_token: "p2" },
      })) as never);
    expect(await placesQuery().queryFn()).toEqual([
      { id: "w1", name: "acme" },
      { id: "w2", name: "sales" },
    ]);
    get.mockRestore();
  });
});
