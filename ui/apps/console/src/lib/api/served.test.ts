// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// No page may call a route this server does not have: the person would see an error for something the release does
// not do. Read from the source: every call the console makes, against the server's own list (`openapi.json`).
// A part whose routes come later is hidden, or stands in WAITING with the row that brings its routes. An entry
// that is served by now, or that nothing calls any more, fails too, so the list only says what is still missing.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { FOREIGN_CATALOGS_SERVED, LINEAGE_SERVED, TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
import { SERVED, type ServedPart } from "#lib/computes/served.ts";
import { WORKSPACE_PAGES } from "#lib/frame/menu.ts";
import { GIT_SERVED } from "#lib/notebooks/served.ts";
import { BACKFILL_SERVED, REPLAY_SERVED } from "#lib/jobs/served.ts";
import { ONBOARDING_SERVED } from "#lib/onboarding-served.ts";
import { BACKUPS_SERVED } from "#lib/org/served.ts";
import { DRIFT_SERVED } from "#lib/projects/served.ts";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";

const SRC = join(import.meta.dirname, "../..");
const DESCRIPTION = join(SRC, "../../../../openapi.json");

/** `/api/v1/w/{ws}/jobs/{job}:run` and the same path in a template string are one route: names say nothing. */
const route = (path: string) =>
  path
    .replace(/\?.*$/, "")
    .replace(/\$?\{(?:[^{}]|\{[^{}]*\})*\}/g, "{}")
    .replace(/^\/api\/v1/, "");

/** Calls of the typed client, and addresses a link or a download opens (always a GET). */
export function calls(source: string): string[] {
  const typed = [...source.matchAll(/\.(GET|POST|PUT|PATCH|DELETE)\(\s*["'`]([^"'`]+)["'`]/g)];
  const links = [...source.matchAll(/`(\/api\/v1\/[^`]*\$\{[^`]*)`/g)];
  return [...typed.map((m) => `${m[1]} ${route(m[2] ?? "")}`), ...links.map((m) => `GET ${route(m[1] ?? "")}`)];
}

function sources(): { file: string; text: string }[] {
  return readdirSync(SRC, { recursive: true, encoding: "utf8" })
    .filter((f) => /\.(ts|svelte)$/.test(f) && !/\.test\.ts$/.test(f) && !/(^|\/)gen\/|\.gen\.ts$/.test(f))
    .map((file) => ({ file, text: readFileSync(join(SRC, file), "utf8") }));
}

/** Called by pages the menu does not open yet, or by a part that has its own row. */
const WAITING: Record<string, readonly string[]> = {
  // One-time codes: `auth/served.ts` keeps them off every page.
  "one-time codes": ["POST /auth/totp", "POST /me/credentials/totp:begin", "POST /me/credentials/totp:finish"],
  // Replay from a task: `jobs/served.ts` keeps its button off the run page.
  "JB-2 replay": ["POST /w/{}/runs/{}:replay"],
  // Backfill: the same file keeps its button and its progress off the job page.
  "JB-2 backfill": ["POST /w/{}/jobs/{}:backfill", "GET /w/{}/jobs/{}/backfills", "POST /w/{}/backfills/{}:cancel"],
  // Access requests: `requests/served.ts` keeps the form off refused pages, and the link to the list off the shares.
  "ACC-S": [
    "GET /w/{}/access-requests",
    "POST /w/{}/access-requests",
    "POST /w/{}/access-requests/{}:approve",
    "POST /w/{}/access-requests/{}:decline",
  ],
  // My files. The SQL editor asks once, takes the 404 as "no files here" and keeps the text in the page.
  "DI1-b1b": ["POST /w/{}/tickets"],
  // The setup page. `onboarding-served.ts` keeps it out of reach until the server has these.
  "AO1 server": ["GET /w/{}/onboarding", "POST /w/{}/onboarding:dismiss", "POST /w/{}/onboarding:restore"],
  // Connections to outside databases and their foreign catalogs.
  "PG-1 piece 12": [
    "GET /w/{}/connections",
    "POST /w/{}/connections",
    "GET /w/{}/connections/{}",
    "GET /w/{}/connections/{}/capabilities",
    "GET /w/{}/connections/{}/sessions",
    "POST /w/{}/connections/{}:test",
    "GET /w/{}/catalogs/{}/schemas/{}/tables",
    "GET /w/{}/catalogs/{}/schemas/{}/tables/{}",
    "POST /w/{}/catalogs/{}:refresh",
  ],
  // Table from a file: the shapes are drafts in the stub; `TABLE_LOADS_SERVED` keeps every link to the page away.
  "WR1-e2": ["POST /w/{}/table-loads", "GET /w/{}/table-loads/{}/preview"],
  // Secrets: the shapes are in the API, the handlers are not mounted; `secrets/served.ts` keeps the pages out of reach.
  "CR1-S handlers": [
    "GET /w/{}/secrets",
    "POST /w/{}/secrets",
    "PATCH /w/{}/secrets/{}",
    "POST /w/{}/secrets/{}:rotate",
  ],
  // The Backups page waits for the backup worker's routes.
  "BKP-1 routes": [
    "GET /org/system/backup-schedule",
    "PUT /org/system/backup-schedule",
    "GET /org/system/backups",
    "POST /org/system/backups",
  ],
  // What changed outside a project: `projects/served.ts` keeps the page out of reach.
  "VC3-S": ["GET /w/{}/projects/{}/targets/{}/drift"],
  // The Lineage tab, and Rename and Drop with their notice: `catalog/served.ts` keeps them off the object's page.
  "LI-1c": ["GET /w/{}/lineage/graph", "GET /w/{}/lineage/impact"],
};

/** What the notebook page's Git panel calls; `notebooks/served.ts` keeps it out of reach (NB2-6). */
const GIT_ROUTES: readonly string[] = [
  "GET /w/{}/git-copies",
  "GET /w/{}/git-copies/{}",
  "GET /w/{}/git-copies/{}/operations/{}",
  "POST /w/{}/git-copies/{}:abort-merge",
  "POST /w/{}/git-copies/{}:checkout",
  "POST /w/{}/git-copies/{}:commit",
  "POST /w/{}/git-copies/{}:discard",
  "POST /w/{}/git-copies/{}:pull",
  "POST /w/{}/git-copies/{}:push",
  "POST /w/{}/git-copies/{}:resolve",
  "POST /w/{}/git-copies/{}:status",
];

/** The pages that are nothing without the routes of WAITING: the menu must not open them. */
const CLOSED_PAGES = ["jobs", "notebooks", "files"];

/** What each part of a compute's page calls. */
const COMPUTE_PARTS: Record<ServedPart, readonly string[]> = {
  sessions: [
    "GET /w/{}/computes/{}/capabilities",
    "GET /w/{}/computes/{}/sessions",
    "POST /w/{}/computes/{}/sessions/{}:close",
  ],
  workload: ["GET /w/{}/computes/{}/capabilities", "GET /w/{}/computes/{}/workload"],
  events: ["GET /w/{}/computes/{}/events"],
  roots: ["GET /w/{}/trust-roots.pem"],
};

describe("the routes the console calls", () => {
  const description = JSON.parse(readFileSync(DESCRIPTION, "utf8")) as {
    paths: Record<string, object>;
    components: { schemas: Record<string, { properties?: object }> };
  };
  const served = new Set(
    Object.entries(description.paths).flatMap(([path, verbs]) =>
      Object.keys(verbs).map((verb) => `${verb.toUpperCase()} ${route(path)}`),
    ),
  );
  const called = new Map<string, string[]>();
  for (const { file, text } of sources()) for (const c of calls(text)) called.set(c, [...(called.get(c) ?? []), file]);
  const waiting = new Set(Object.values(WAITING).flat());
  const parts = Object.entries(COMPUTE_PARTS) as [ServedPart, readonly string[]][];
  const closed = new Set(parts.filter(([part]) => !SERVED[part]).flatMap(([, routes]) => routes));
  if (!GIT_SERVED) for (const c of GIT_ROUTES) closed.add(c);

  it("are served, or wait for the row that brings them", () => {
    const missing = [...called]
      .filter(([c]) => !served.has(c) && !waiting.has(c) && !closed.has(c))
      .map(([c, files]) => `${c} (${files.join(", ")})`);
    expect(missing.sort()).toEqual([]);
  });

  it("leave the waiting list once they are served or nothing calls them", () => {
    expect([...waiting].filter((c) => served.has(c) || !called.has(c))).toEqual([]);
  });

  it("open a part of the compute page exactly when the server answers all of it", () => {
    for (const [part, routes] of parts) {
      expect(
        routes.filter((c) => !called.has(c)),
        part,
      ).toEqual([]);
      expect(SERVED[part], part).toBe(routes.every((c) => served.has(c)));
    }
  });

  it("open the Git panel exactly when the server answers all of it", () => {
    expect(GIT_ROUTES.filter((c) => !called.has(c))).toEqual([]);
    expect(GIT_SERVED).toBe(GIT_ROUTES.every((c) => served.has(c)));
  });

  it("open Replay on a finished run exactly when the server answers it", () => {
    expect(REPLAY_SERVED).toBe(served.has("POST /w/{}/runs/{}:replay"));
  });

  it("lead to the guided setup only when the server answers all of it", () => {
    // Not "exactly when": the page also waits for the address its agent prompt names (onboarding-served.ts).
    if (ONBOARDING_SERVED) expect(WAITING["AO1 server"]?.filter((c) => !served.has(c)) ?? []).toEqual([]);
  });

  it("lead to Backups only when the server answers all of it", () => {
    // Not "exactly when": the page also waits for the restore command on the host (org/served.ts).
    if (BACKUPS_SERVED) expect(WAITING["BKP-1 routes"]?.filter((c) => !served.has(c)) ?? []).toEqual([]);
  });

  it("link to the access requests exactly when the server answers all of them", () => {
    expect(ACCESS_REQUESTS_SERVED).toBe(WAITING["ACC-S"]?.every((c) => served.has(c)) ?? true);
  });

  it("open Backfill on a job exactly when the server answers all of it", () => {
    expect(BACKFILL_SERVED).toBe(WAITING["JB-2 backfill"]?.every((c) => served.has(c)) ?? true);
    // Its progress lists one backfill's runs, and the server refuses a filter it does not know.
    const runs = description.paths["/api/v1/w/{ws}/runs"] as { get: { parameters?: { name?: string }[] } };
    if (BACKFILL_SERVED) expect(runs.get.parameters?.map((p) => p.name)).toContain("backfill");
  });

  it("open the changes outside a project exactly when the server answers them", () => {
    expect(DRIFT_SERVED).toBe(served.has("GET /w/{}/projects/{}/targets/{}/drift"));
  });

  it("show lineage exactly when the server answers its reads", () => {
    expect(LINEAGE_SERVED).toBe(WAITING["LI-1c"]?.every((c) => served.has(c)) ?? true);
  });

  it("offer to register a database exactly when a new catalog can name a connection", () => {
    const fields = description.components.schemas["CatalogCreate"]?.properties ?? {};
    expect(fields).toHaveProperty("name");
    expect(FOREIGN_CATALOGS_SERVED).toBe("connection" in fields);
  });

  it("lead to Table from a file exactly when the server loads one", () => {
    const routes = ["POST /w/{}/table-loads", "GET /w/{}/table-loads/{}/preview"];
    expect(routes.filter((c) => !called.has(c))).toEqual([]);
    expect(TABLE_LOADS_SERVED).toBe(routes.every((c) => served.has(c)));
  });

  it("belong to no page the menu opens while they wait", () => {
    expect(CLOSED_PAGES.filter((p) => WORKSPACE_PAGES.has(p))).toEqual([]);
  });

  it("are found in a typed call, a link and a path with a method", () => {
    expect(
      calls(
        'api.GET("/api/v1/w/{ws}/jobs/{job}", {}); api.POST(\n "/api/v1/me/tokens"); const a = `/api/v1/w/${ws}/x?y=${z}`;',
      ),
    ).toEqual(["GET /w/{}/jobs/{}", "POST /me/tokens", "GET /w/{}/x"]);
    expect(route("/api/v1/w/${encode({ ws })}/jobs/{job}:run")).toBe("/w/{}/jobs/{}:run");
  });
});
