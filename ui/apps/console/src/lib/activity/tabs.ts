// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The tabs of Activity, each at an address of its own, and what an address asks a tab for. The page has two filters of
// its own, "Find" and "Only problems"; the others come by a link ("the failed queries of etl-m") and can be taken off.
import { shownMenu, type MenuPage } from "#lib/frame/menu.ts";
import { DEFAULT_FILTERS, parseFilters, type Filters } from "#lib/queries/model.ts";
import { RUN_STATES } from "#lib/jobs/model.ts";

export const ACTIVITY_TABS = ["activity", "queries", "runs", "alerts", "requests"] as const;
export type ActivityTab = (typeof ACTIVITY_TABS)[number];

const isTab = (id: string): id is ActivityTab => (ACTIVITY_TABS as readonly string[]).includes(id);

/** The pages of Activity a person gets, by the capability report's menu; all of them without a report. */
export const activityPages = (menu: readonly string[] | undefined, requests?: boolean): readonly MenuPage[] =>
  shownMenu(menu, requests).find((e) => e.id === "activity")?.pages ?? [];

/** Those that are tabs. Health is not one: it says how the system is, not what happened. */
export const activityTabs = (pages: readonly MenuPage[]): { id: ActivityTab; path: string }[] =>
  pages.flatMap(({ id, path }) => (isTab(id) ? [{ id, path }] : []));

const TRIGGERS = ["cron", "manual", "backfill"] as const;

export type Asked = {
  queries: Filters;
  run: { state?: (typeof RUN_STATES)[number]; trigger?: (typeof TRIGGERS)[number] };
  /** The person's own alerts only. */
  mine: boolean;
};

/** The parameters of the address that filter, by tab; a value the server would refuse is passed over. */
const PARAMS: Partial<Record<ActivityTab, readonly string[]>> = {
  queries: ["person", "status", "compute", "source", "reported", "time"],
  runs: ["state", "trigger"],
  alerts: ["owner"],
};

type Params = Pick<URLSearchParams, "get">;

/** Everybody's queries of the last 30 days, for whoever may see them; a link may ask for fewer. */
export function asked(tab: ActivityTab, params: Params, canEveryone: boolean): Asked {
  const of: Params = { get: (name) => (PARAMS[tab]?.includes(name) ? params.get(name) : null) };
  const state = RUN_STATES.find((s) => s === of.get("state"));
  const trigger = TRIGGERS.find((t) => t === of.get("trigger"));
  return {
    queries: {
      ...parseFilters(of, canEveryone),
      person: canEveryone && of.get("person") !== "me" ? "everyone" : "me",
      ...(of.get("time") === null ? { time: "30d" as const } : {}),
    },
    run: { ...(state ? { state } : {}), ...(trigger ? { trigger } : {}) },
    mine: of.get("owner") === "me",
  };
}

/** The filters that are on: the parameter of each, which taking it off drops. */
export function filtersOn(tab: ActivityTab, params: Params, a: Asked): string[] {
  const on: Record<string, boolean> = {
    person: params.get("person") === "me",
    status: a.queries.status !== DEFAULT_FILTERS.status,
    compute: a.queries.compute !== "",
    source: a.queries.source !== "",
    reported: a.queries.reported !== "",
    time: params.get("time") !== null && a.queries.time !== "30d",
    state: a.run.state !== undefined,
    trigger: a.run.trigger !== undefined,
    owner: a.mine,
  };
  return (PARAMS[tab] ?? []).filter((p) => on[p]);
}

const OPENS = ["query", "alert", "request"] as const;
export type Opened = { kind: (typeof OPENS)[number]; id: string };

/** What the address shows the details of (`?open=query:01J…`). */
export function opened(params: Params): Opened | undefined {
  const [, kind, id] = /^([a-z]+):(.+)$/.exec(params.get("open") ?? "") ?? [];
  const known = OPENS.find((k) => k === kind);
  return known && id ? { kind: known, id } : undefined;
}
