// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// No page may call a route this server does not have: the person would see an error for something the release does
// not do. Read from the source: every call the console makes, against the server's own list (`openapi.json`).
// A part whose routes come later is hidden, or stands in WAITING with the row that brings its routes. An entry
// that is served by now, or that nothing calls any more, fails too, so the list only says what is still missing.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  FOREIGN_CATALOGS_SERVED,
  LINEAGE_SERVED,
  LIVE_CHANGES_SERVED,
  TABLE_LOADS_SERVED,
  USED_BY_SERVED,
} from "#lib/catalog/served.ts";
import { SERVED, type ServedPart } from "#lib/computes/served.ts";
import { WORKSPACE_PAGES } from "#lib/frame/menu.ts";
import { GIT_SERVED } from "#lib/notebooks/served.ts";
import { BACKFILL_SERVED, REPLAY_SERVED } from "#lib/jobs/served.ts";
import { ONBOARDING_SERVED } from "#lib/onboarding-served.ts";
import { DRIFT_SERVED } from "#lib/projects/served.ts";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
import { SECRETS_SERVED } from "#lib/secrets/served.ts";
import { MY_FILES_SERVED } from "#lib/sql/served.ts";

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
  // Replay from a task: `jobs/served.ts` keeps its button off the run page.
  "JB-2 replay": ["POST /w/{}/runs/{}:replay"],
  // My files. The SQL editor asks once, takes the 404 as "no files here" and keeps the text in the page.
  "DI1-b1b": ["POST /w/{}/tickets"],
  // What a connection's test found, its sessions, and the foreign catalogs of outside databases.
  "PG-1 piece 12": [
    "GET /w/{}/connections/{}/capabilities",
    "GET /w/{}/connections/{}/sessions",
    "GET /w/{}/catalogs/{}/schemas/{}/tables",
    "GET /w/{}/catalogs/{}/schemas/{}/tables/{}",
    "POST /w/{}/catalogs/{}:refresh",
  ],
  // What changed outside a project: `projects/served.ts` keeps the page out of reach.
  "VC3-S": ["GET /w/{}/projects/{}/targets/{}/drift"],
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

/** What a PostgreSQL source's live changes call; `LIVE_CHANGES_SERVED` keeps them off the pages (CDC-1c). */
const LIVE_ROUTES: readonly string[] = [
  "POST /w/{}/connections/{}:cdc-check",
  "POST /w/{}/cdc/slots/{}:drop",
  "POST /w/{}/cdc/slots/{}:mark-handled",
  "GET /w/{}/ingest/streams",
  "GET /w/{}/ingest/streams/{}",
  "GET /w/{}/ingest/streams/{}/events",
  "POST /w/{}/ingest/streams/{}:detach",
  "POST /w/{}/ingest/streams/{}:resync",
  "POST /w/{}/resync-requests/{}:confirm",
];

/** The pages that are nothing without the routes of WAITING: the menu must not open them. */
const CLOSED_PAGES = ["jobs", "notebooks"];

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
  if (!LIVE_CHANGES_SERVED) for (const c of LIVE_ROUTES) closed.add(c);
  if (!GIT_SERVED) for (const c of GIT_ROUTES) closed.add(c);

  it("are served, or wait for the row that brings them", () => {
    const missing = [...called]
      .filter(([c]) => !served.has(c) && !waiting.has(c) && !closed.has(c))
      .map(([c, files]) => `${c} (${files.join(", ")})`);
    expect(missing.sort()).toEqual([]);
  });

  it("list the query files exactly when the server opens them", () => {
    expect(MY_FILES_SERVED).toBe(served.has("POST /w/{}/tickets"));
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

  it("open the Git panel only when the server answers all of it", () => {
    expect(GIT_ROUTES.filter((c) => !called.has(c))).toEqual([]);
    // Not "exactly when": the routes are mounted before anything can clone or run (notebooks/served.ts).
    if (GIT_SERVED) expect(GIT_ROUTES.filter((c) => !served.has(c))).toEqual([]);
  });

  it("open Replay on a finished run exactly when the server answers it", () => {
    expect(REPLAY_SERVED).toBe(served.has("POST /w/{}/runs/{}:replay"));
  });

  it("lead to the guided setup only when the server answers all of it", () => {
    // Not "exactly when": the page also waits for the address its agent prompt names (onboarding-served.ts).
    const routes = ["GET /w/{}/onboarding", "POST /w/{}/onboarding:dismiss", "POST /w/{}/onboarding:restore"];
    if (ONBOARDING_SERVED) expect(routes.filter((c) => !served.has(c))).toEqual([]);
  });

  it("link to the access requests exactly when the server answers all of them", () => {
    const routes = [...called.keys()].filter((c) => c.includes("/access-requests"));
    expect(routes.length).toBe(4);
    expect(ACCESS_REQUESTS_SERVED).toBe(routes.every((c) => served.has(c)));
  });

  it("open Backfill on a job exactly when the server answers all of it", () => {
    const routes = ["POST /w/{}/jobs/{}:backfill", "GET /w/{}/jobs/{}/backfills", "POST /w/{}/backfills/{}:cancel"];
    expect(BACKFILL_SERVED).toBe(routes.every((c) => served.has(c)));
    // Its progress lists one backfill's runs, and the server refuses a filter it does not know.
    const runs = description.paths["/api/v1/w/{ws}/runs"] as { get: { parameters?: { name?: string }[] } };
    if (BACKFILL_SERVED) expect(runs.get.parameters?.map((p) => p.name)).toContain("backfill");
  });

  it("open the secrets page exactly when the server answers all of it", () => {
    const routes = [
      "GET /w/{}/secrets",
      "POST /w/{}/secrets",
      "PATCH /w/{}/secrets/{}",
      "POST /w/{}/secrets/{}:rotate",
    ];
    expect(routes.filter((c) => !called.has(c))).toEqual([]);
    expect(SECRETS_SERVED).toBe(routes.every((c) => served.has(c)));
  });

  it("open the changes outside a project exactly when the server answers them", () => {
    expect(DRIFT_SERVED).toBe(served.has("GET /w/{}/projects/{}/targets/{}/drift"));
  });

  it("show lineage exactly when the server answers its reads", () => {
    const routes = ["GET /w/{}/lineage/graph", "GET /w/{}/lineage/impact"];
    expect(routes.filter((c) => !called.has(c))).toEqual([]);
    expect(LINEAGE_SERVED).toBe(routes.every((c) => served.has(c)));
  });

  it("show what uses an object exactly when the server answers it", () => {
    const route = "GET /w/{}/lineage/used-by";
    expect(called.has(route)).toBe(true);
    expect(USED_BY_SERVED).toBe(served.has(route));
  });

  it("offer to register a database exactly when a new catalog can name a connection", () => {
    const fields = description.components.schemas["CatalogCreate"]?.properties ?? {};
    expect(fields).toHaveProperty("name");
    expect(FOREIGN_CATALOGS_SERVED).toBe("connection" in fields);
  });

  it("open live changes only when the server answers all of it", () => {
    expect(LIVE_ROUTES.filter((c) => !called.has(c))).toEqual([]);
    // Not "exactly when": the routes are mounted before a worker signs in to a source (catalog/served.ts).
    if (LIVE_CHANGES_SERVED) expect(LIVE_ROUTES.filter((c) => !served.has(c))).toEqual([]);
  });

  it("lead to Load data exactly when the server loads one", () => {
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
