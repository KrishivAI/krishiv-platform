// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Home's data: what needs the caller first (their firing alerts, failed runs and requests to decide), what they last
// worked on (served `GET …/home`, which goes back an hour, and their own queries before that), what runs now and next,
// two charts of a dashboard, and whether there is a table to work with at all. Home's answer knows a query or a run by
// its id alone, so the query and run lists give the names and the pages' addresses.
import type { AlertObject } from "#lib/alerts/document.ts";
import { readAlert } from "#lib/alerts/document.ts";
import { conditionText } from "#lib/alerts/text.ts";
import { api, body } from "#lib/api/client.ts";
import type { components, paths } from "#lib/api/schema.gen.ts";
import { readDashboard, type Dashboard, type Panel } from "#lib/dashboards/document.ts";
import { dashboardsKey } from "#lib/dashboards/queries.ts";
import * as m from "#lib/i18n/gen/home.ts";
import type { Job, JobFire, Run } from "#lib/jobs/model.ts";
import { stateView, type QueryRecord } from "#lib/queries/model.ts";
import { listText } from "#lib/queries/words.ts";
import type { QueryAt } from "#lib/query.ts";
import type { AccessRequest } from "#lib/requests/queries.ts";
import { askedLevel } from "#lib/share/levels.ts";
import { levelWord } from "#lib/share/level-words.ts";
import type { IconName } from "#lib/ui/icons.ts";

export type HomeBody = components["schemas"]["HomeBody"];
export type RecentItem = components["schemas"]["RecentItem"];

/** The rows a panel of Home shows; the lists have the rest. */
export const ROWS_SHOWN = 4;
const RUNS_POLL_MS = 10_000;
/** How many pages of a list are read to find its newest. */
const MOST_PAGES = 5;

export const homeQuery = (ws: string) => ({
  queryKey: ["w", ws, "home"],
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/home", { params: { path: { ws } } })),
  staleTime: 0,
});

type Source = NonNullable<NonNullable<paths["/api/v1/w/{ws}/queries"]["get"]["parameters"]["query"]>["source"]>;
/** What a person sends queries with. `other` is a client without a name, or the platform in their name (an alert's look). */
const SENT: readonly Source[] = ["sql_editor", "notebook", "bi_tool", "agent"];

/**
 * The caller's newest queries, for the names of the recent ones. An alert that looks every minute fills a page with its
 * own queries: then those of each client are read too.
 */
export const ownQueriesQuery = (ws: string, me: string | undefined, enabled: boolean) => ({
  // Under `query`, so a `query.state` event refreshes them (keys in query.ts).
  queryKey: ["w", ws, "query", "home", me ?? ""],
  queryFn: async (): Promise<QueryRecord[]> => {
    const read = async (source?: Source) =>
      body(
        await api.GET("/api/v1/w/{ws}/queries", {
          params: { path: { ws }, query: { person: me ?? "", page_size: 50, ...(source && { source }) } },
        }),
      );
    const { items, next_page_token: more } = await read();
    if (!more || !items.some((q) => q.source === "other")) return items;
    const sent = (await Promise.all(SENT.map(read))).flatMap((page) => page.items);
    return [...items, ...sent.filter((q) => !items.some((had) => had.id === q.id))];
  },
  enabled: enabled && me !== undefined,
  staleTime: 0,
});

// Both under `run`, so a `run.state` event refreshes them.
/** The workspace's newest runs that run. */
export const homeRunsQuery = (ws: string, enabled: boolean) => ({
  queryKey: ["w", ws, "run", "list", "home", "running"],
  queryFn: async (): Promise<Run[]> =>
    body(await api.GET("/api/v1/w/{ws}/runs", { params: { path: { ws }, query: { state: "running", page_size: 50 } } }))
      .items,
  enabled,
  staleTime: 0,
  refetchInterval: RUNS_POLL_MS,
});

/** A failed run as a row needs it. */
export type FailedRun = Pick<Run, "id" | "job_id" | "job_name" | "state" | "queued_at" | "ended_at">;

/**
 * The caller's jobs whose last run failed, each as that run, newest first. Home's own `failed_runs` is always empty, and
 * the run list has no filter for the caller's jobs, so each job gives the run that ended last. The job list has its own
 * order, so all of the failing ones are read.
 */
export const failedRunsQuery = (ws: string, enabled: boolean) => ({
  queryKey: ["w", ws, "run", "list", "home", "failed"],
  queryFn: async (): Promise<FailedRun[]> => {
    const path = { ws };
    const jobs: Job[] = [];
    let token: string | undefined;
    for (let i = 0; i < MOST_PAGES; i += 1) {
      const query = { owner: "me", failing: true, page_size: 1_000, ...(token ? { page_token: token } : {}) };
      const page = body(await api.GET("/api/v1/w/{ws}/jobs", { params: { path, query } }));
      jobs.push(...page.items);
      token = page.next_page_token ?? undefined;
      if (!token) break;
    }
    return newest(
      jobs.flatMap(({ id, name, last_ended_run: run }): FailedRun[] =>
        run ? [{ ...run, state: run.state as Run["state"], job_id: id, job_name: name }] : [],
      ),
    );
  },
  enabled,
  staleTime: 0,
  refetchInterval: 60_000,
});
type Ended = Pick<Run, "queued_at" | "ended_at">;
const endOf = (run: Ended) => run.ended_at ?? run.queued_at;
const newest = <T extends Ended>(runs: readonly T[]): T[] =>
  [...runs].sort((a, b) => Date.parse(endOf(b)) - Date.parse(endOf(a)));

const STEPS: readonly [Intl.RelativeTimeFormatUnit, number][] = [
  ["day", 86_400_000],
  ["hour", 3_600_000],
  ["minute", 60_000],
];

/** `10 minutes ago`, `yesterday`; under a minute `now`. */
export function agoText(iso: string, now: number, locale?: string): string {
  const past = Math.max(0, now - Date.parse(iso));
  if (!Number.isFinite(past)) return "";
  const format = new Intl.RelativeTimeFormat(locale, { numeric: "auto" });
  const [unit, size] = STEPS.find(([, ms]) => past >= ms) ?? (["second", Infinity] as const);
  // `-0` would read "in 0 seconds" where a language has no word for now.
  return format.format(-Math.floor(past / size) || 0, unit);
}

/** The same at the start of a line: `Yesterday`. */
export function agoStart(iso: string, now: number, locale?: string): string {
  const [first = "", ...rest] = agoText(iso, now, locale);
  return first.toLocaleUpperCase(locale) + rest.join("");
}

/** `8 min`, `3 hr`: how long something runs so far, in whole units; under a minute in seconds. */
export function forText(ms: number, locale?: string): string {
  const [unit, size] =
    STEPS.find(([u, step]) => ms >= (u === "minute" ? step : 2 * step)) ?? (["second", 1000] as const);
  return new Intl.NumberFormat(locale, { style: "unit", unit, unitDisplay: "short" }).format(
    Math.max(0, Math.floor(ms / size)),
  );
}

export type Target =
  | { kind: "alert"; alert: string }
  | { kind: "run"; job: string; run: string }
  /** The engine's id names one query only with the compute and the session it ran in. */
  | { kind: "query"; query: string; at: QueryAt }
  | { kind: "requests" };

/** A row of "Needs you". */
export type AttentionRow = {
  id: string;
  what: string;
  /** Empty when the row's name says it all. */
  why: string;
  at: string;
  target: Target;
};

const runTarget = (run: FailedRun): Target => ({ kind: "run", job: run.job_id, run: run.id });

/** The caller's firing alerts, newest first, then the failed runs of their jobs. */
export function attentionRows(
  alerts: readonly AlertObject[],
  failed: readonly FailedRun[],
  locale?: string,
): AttentionRow[] {
  const firing = alerts
    .filter((a) => a.enabled && a.state === "triggered")
    .map((a): AttentionRow => {
      const { condition } = readAlert(a.document);
      return {
        id: a.id,
        what: m.homeAlert({ name: a.name }),
        why: condition ? conditionText(condition, locale) : "",
        at: a.state_since,
        target: { kind: "alert", alert: a.id },
      };
    })
    .sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  return [
    ...firing,
    ...failed.map((run): AttentionRow => ({
      id: run.id,
      what: (run.state === "timed_out" ? m.homeRunTimedOut : m.homeRunFailed)({ job: run.job_name }),
      why: "",
      at: endOf(run),
      target: runTarget(run),
    })),
  ];
}

/** What somebody asks this person for, newest first. */
export const requestRows = (open: readonly AccessRequest[]): AttentionRow[] =>
  open
    .map((r): AttentionRow => {
      const level = askedLevel(r.object, r.verbs);
      const [who, name] = [r.requester.name ?? r.requester.id, r.name];
      return {
        id: r.id,
        what:
          level === "view"
            ? m.homeAsksRead({ who, name })
            : level
              ? m.homeAsksLevel({ who, name, level: levelWord(level) })
              : m.homeAsks({ who, name }),
        why: "",
        at: r.created_at,
        target: { kind: "requests" },
      };
    })
    .sort((a, b) => Date.parse(b.at) - Date.parse(a.at));

const KIND: Record<RecentItem["kind"], () => string> = {
  query: m.homeKindQuery,
  notebook: m.homeKindNotebook,
  run: m.homeKindRun,
};

const KIND_ICON: Record<RecentItem["kind"], IconName> = { query: "code", notebook: "file", run: "jobs" };

/** A row of "Continue". The kind stands in for a name the lists do not know. */
export type RecentRow = { id: string; title: string; kind: string; icon: IconName; at: string; target?: Target };

/** How much of a query's text these short lists show: one line on a phone. The query's page has the rest. */
const NAME_TEXT = 40;

/** A query in one line. A leading comment is often its name, so that alone, without the dashes. */
function nameOf(text?: string | null): string {
  const first = listText(text ?? "");
  const name = first.startsWith("--") ? first.replace(/^--+\s*/, "") : (text ?? "").replace(/\s+/g, " ").trim();
  const letters = [...name];
  if (letters.length <= NAME_TEXT) return name;
  const cut = letters.slice(0, NAME_TEXT - 1).join("");
  const word = cut.lastIndexOf(" ");
  // At the end of a word, unless one long word takes most of the line.
  return `${(word > NAME_TEXT / 2 ? cut.slice(0, word) : cut).replace(/[\s,(]+$/, "")}…`;
}

/** What Home's own answer calls a query, its statement; one that was not sent as a statement has its whole key. */
export const recentId = (q: QueryRecord): string => q.statement_id ?? q.id;
const queryTarget = (q: QueryRecord): Target => ({
  kind: "query",
  query: q.query_id,
  at: { compute: q.compute_id, session: q.session_id },
});

export function recentRow(item: RecentItem, queries: readonly QueryRecord[]): RecentRow {
  const record = item.kind === "query" ? queries.find((q) => recentId(q) === item.id) : undefined;
  const kind = (KIND[item.kind] as (() => string) | undefined)?.() ?? item.kind;
  const name = nameOf(record?.statement_text);
  return {
    id: item.id,
    title: name || kind,
    kind,
    icon: (KIND_ICON[item.kind] as IconName | undefined) ?? "file",
    at: item.at,
    ...(record && { target: queryTarget(record) }),
  };
}

/**
 * What the person last worked on, newest first: Home's own answer, then their earlier queries. The same text run again
 * is one row; a query without a record has no name and no page, so it is left out unless none has one. `ran`: the ids of
 * what dashboards ran, which is no work of the person's; nor is an alert's look at its query or a table load. Both have
 * the source `other`, as has a query from a client the server does not know by name, which is theirs. Only the platform's
 * own have a statement, for the hour that it is kept: an older one is known by the text of a newer one.
 * A query that only looks like a chart's stays: it may be theirs.
 */
export function continueRows(
  recent: readonly RecentItem[],
  queries: readonly QueryRecord[],
  ran: ReadonlySet<string>,
): RecentRow[] {
  const known = new Set(recent.map((r) => r.id));
  const byId = new Map(queries.map((q) => [recentId(q), q]));
  const looks = queries.filter((q) => q.source === "other" && q.statement_id);
  const looked = new Set(looks.map((q) => q.statement_text?.trim()));
  const platforms = (q: QueryRecord) =>
    q.source === "other" && (Boolean(q.statement_id) || looked.has(q.statement_text?.trim()));
  const earlier = queries.flatMap((q): RecentItem[] => {
    const id = recentId(q);
    if (known.has(id) || q.phase === "live" || q.job_run_id || platforms(q)) return [];
    const at = q.submitted_at ?? q.started_at;
    return at ? [{ kind: "query", id, state: q.state, at }] : [];
  });
  const texts = new Set<string>();
  return [...recent, ...earlier]
    .sort((a, b) => Date.parse(b.at) - Date.parse(a.at))
    .filter((item) => {
      const record = item.kind === "query" ? byId.get(item.id) : undefined;
      if (ran.has(item.id) || (record && ran.has(record.id))) return false;
      const text = record?.statement_text?.trim();
      if (!text) return item.kind !== "query" || queries.length === 0;
      if (texts.has(text)) return false;
      texts.add(text);
      return true;
    })
    .slice(0, ROWS_SHOWN)
    .map((item) => recentRow(item, queries));
}

/** A row of "Running now"; `since` is absent until it starts. */
export type RunningRow = {
  id: string;
  title: string;
  icon: IconName;
  word: string;
  on: string;
  since?: string;
  target: Target;
};

/** The runs that run (only those are asked for), then the caller's queries that do not belong to one of them. The statements of
 * Home's own charts are left out: they are no work of the person's. */
export function runningRows(
  queries: readonly QueryRecord[],
  runs: readonly Run[],
  own: ReadonlySet<string>,
): RunningRow[] {
  const shown = new Set(runs.map((r) => r.id));
  return [
    ...runs.map((run): RunningRow => {
      return {
        id: run.id,
        title: run.job_name,
        icon: "jobs",
        word: stateView("running").word,
        on: "",
        ...(run.started_at && { since: run.started_at }),
        target: runTarget(run),
      };
    }),
    ...queries
      .filter((q) => (!q.job_run_id || !shown.has(q.job_run_id)) && !own.has(q.statement_id ?? ""))
      .map((q): RunningRow => {
        return {
          id: q.id,
          title: nameOf(q.statement_text ?? "") || m.homeKindQuery(),
          icon: "code",
          word: stateView(q.state).word,
          on: q.compute_name ?? "",
          ...(q.started_at && { since: q.started_at }),
          target: queryTarget(q),
        };
      }),
  ];
}

/** The jobs that run next, soonest first; a paused one does not. */
export const nextFires = (fires: readonly JobFire[], now: number): JobFire[] =>
  fires
    .filter((f) => !f.paused && Date.parse(f.fire_time) > now)
    .filter((f, i, all) => all.findIndex((other) => other.job_id === f.job_id) === i)
    .slice(0, ROWS_SHOWN);

/** `tomorrow, 05:40`; a later day by its date. The day is the one of the person's own time zone. */
export function soonText(iso: string, now: number, locale?: string, timeZone?: string): string {
  const at = Date.parse(iso);
  if (!Number.isFinite(at)) return iso;
  const dayOf = (t: number) => Date.parse(new Intl.DateTimeFormat("en-CA", { timeZone }).format(t));
  const days = Math.round((dayOf(at) - dayOf(now)) / 86_400_000);
  const day =
    days === 0 || days === 1
      ? new Intl.RelativeTimeFormat(locale, { numeric: "auto" }).format(days, "day")
      : new Intl.DateTimeFormat(locale, { weekday: "short", day: "numeric", month: "short", timeZone }).format(at);
  const time = new Intl.DateTimeFormat(locale, {
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
    timeZone,
  }).format(at);
  return m.homeAt({ day, time });
}

/** `none`: the person sees no schema. `empty`: schemas, and no table in them. `begun`: only a part of the sample data. */
export type Holds = "none" | "empty" | "begun" | "some";
const TABLES: ReadonlySet<string> = new Set(["table", "view", "metric_view", "materialized_view", "streaming_table"]);
/** How many are looked at at a time. */
const AT_ONCE = 8;
/** The sample data's place, and its tables in the order an install makes them. */
const SAMPLE = {
  catalog: "samples",
  schema: "tpch",
  tables: ["region", "nation", "supplier", "customer", "part", "partsupp", "orders", "lineitem"],
};
/**
 * Whether the tables of the sample's schema are what an install that has not ended made: the first few in its order
 * and no other. A person's own table there, or one of the sample that they were given, is data.
 */
export const sampleBegun = (names: readonly string[]): boolean =>
  names.length < SAMPLE.tables.length && SAMPLE.tables.slice(0, names.length).every((name) => names.includes(name));

const groupsOf = <T>(all: readonly T[]): T[][] =>
  Array.from({ length: Math.ceil(all.length / AT_ONCE) }, (_, i) => all.slice(i * AT_ONCE, (i + 1) * AT_ONCE));

type Page<T> = { items: T[]; next_page_token?: string | null | undefined };
/** Every page of a list, one after the other. */
async function* pagesOf<T>(read: (query: { page_size: string; page_token?: string }) => Promise<Page<T>>) {
  let token: string | null | undefined;
  do {
    const page: Page<T> = await read({ page_size: "1000", ...(token ? { page_token: token } : {}) });
    yield page.items;
    token = page.next_page_token;
  } while (token);
}

/**
 * Whether the person can open a table. No read says so, so the catalogs are walked until the first one, a few at a
 * time: only where all of them are empty is every one looked at, and leaving the page ends it. Read once a visit: the
 * first day stays on the page while its sample data loads.
 */
export const holdsQuery = (ws: string) => ({
  // Not under `home`, which other changes read again.
  queryKey: ["w", ws, "home-data"],
  queryFn: async ({ signal }: { signal: AbortSignal }): Promise<Holds> => {
    const own: { id: string; name: string; kind: string }[] = [];
    for await (const items of pagesOf(async (query) =>
      body(await api.GET("/api/v1/w/{ws}/catalogs", { params: { path: { ws }, query }, signal })),
    )) {
      own.push(...items.filter((c) => c.kind !== "system"));
      // A foreign catalog is somebody's database: its tables are not in these lists.
      if (own.some((c) => c.kind !== "managed")) return "some";
    }
    const samples = own.find((c) => c.name === SAMPLE.catalog)?.id;
    const held = async (s: { id: string; catalog_id: string; name: string }): Promise<Holds> => {
      const path = { ws, sch: s.id };
      const tables: string[] = [];
      const sample = s.catalog_id === samples && s.name === SAMPLE.schema;
      for await (const items of pagesOf(async (query) =>
        body(await api.GET("/api/v1/w/{ws}/schemas/{sch}/objects", { params: { path, query }, signal })),
      )) {
        tables.push(...items.filter((o) => TABLES.has(o.kind)).map((o) => o.name));
        if (!sample && tables.length > 0) return "some";
      }
      if (tables.length === 0) return "empty";
      return sampleBegun(tables) ? "begun" : "some";
    };
    let looked = 0;
    let begun = false;
    for (const { id: cat } of own) {
      const path = { ws, cat };
      for await (const items of pagesOf(async (query) =>
        body(await api.GET("/api/v1/w/{ws}/catalogs/{cat}/schemas", { params: { path, query }, signal })),
      )) {
        looked += items.length;
        for (const some of groupsOf(items)) {
          const all = await Promise.all(some.map(held));
          if (all.includes("some")) return "some";
          begun ||= all.includes("begun");
        }
      }
    }
    return begun ? "begun" : looked > 0 ? "empty" : "none";
  },
  staleTime: Infinity,
  gcTime: 0,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
});

/** A dashboard as Home needs it: up to two of its charts. */
export type HomeBoard = { id: string; version: number; board: Dashboard; charts: Panel[] };
const BOARDS_READ = 3;
export const CHARTS_SHOWN = 2;

/** The dashboards changed last; Home shows the charts of the first that has any. */
export const homeBoardsQuery = (ws: string, enabled: boolean) => ({
  queryKey: [...dashboardsKey(ws), "home"],
  queryFn: async (): Promise<HomeBoard[]> => {
    // The list is by name and has no other order, so the whole of it is read.
    const all: components["schemas"]["ObjectSummary"][] = [];
    let token: string | undefined;
    for (let i = 0; i < MOST_PAGES; i += 1) {
      const query = { page_size: 1_000, ...(token ? { page_token: token } : {}) };
      const page = body(await api.GET("/api/v1/w/{ws}/dashboards", { params: { path: { ws }, query } }));
      all.push(...page.items);
      token = page.next_page_token ?? undefined;
      if (!token) break;
    }
    all.sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at));
    const read = await Promise.allSettled(
      all.slice(0, BOARDS_READ).map(async ({ id }) => {
        const path = { ws, dashboard: id };
        const object = body(await api.GET("/api/v1/w/{ws}/dashboards/{dashboard}", { params: { path } }));
        const board = readDashboard(object.document);
        return { id, version: object.version, board, charts: chartsOf(board.panels) };
      }),
    );
    // One that went away, or that cannot be read, is not Home's to explain.
    return read.flatMap((r) => (r.status === "fulfilled" ? [r.value] : []));
  },
  enabled,
  staleTime: 5 * 60_000,
  retry: false,
});

/** A dashboard's first charts, in the order they are read. */
export const chartsOf = (panels: readonly Panel[]): Panel[] =>
  panels
    .filter((p) => (p.viz.type === "line" || p.viz.type === "bar") && p.source.type !== "none")
    .sort((a, b) => a.grid.y - b.grid.y || a.grid.x - b.grid.x)
    .slice(0, CHARTS_SHOWN);

/**
 * How many columns each part takes, of 12 and in a very wide window of 18, so that every row is full: "Needs you" takes
 * a row, or two thirds of the wide one; the others share theirs, and what is left over at the end is wider.
 */
export function partWidths(needs: boolean, others: number): { of12: number; of18: number }[] {
  const beside = needs && others > 0 ? 1 : 0;
  const rest = (others - beside) % 3;
  return [
    ...(needs ? [{ of12: 12, of18: beside ? 12 : 18 }] : []),
    ...Array.from({ length: others }, (_, i) => ({
      of12: others % 2 === 1 && i === others - 1 ? 12 : 6,
      of18: rest > 0 && i >= others - rest ? 18 / rest : 6,
    })),
  ];
}
