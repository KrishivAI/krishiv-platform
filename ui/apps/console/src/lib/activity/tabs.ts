// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The tabs of Activity: queries, runs, alerts and health, each a page with an address of its own. A tab shows only when
// the capability report names its area and this console build has its page; "jobs" stands for runs.
import { WORKSPACE_PAGES } from "#lib/frame/menu.ts";

export const ACTIVITY_TABS = [
  { id: "queries", area: "queries" },
  { id: "runs", area: "jobs" },
  { id: "alerts", area: "alerts" },
  { id: "health", area: "monitoring" },
] as const;
export type ActivityTab = (typeof ACTIVITY_TABS)[number]["id"];

/** The tabs a person gets, in order; `here`, the page that is open, is always among them. */
export function activityTabs(
  menu: readonly string[] | undefined,
  here?: ActivityTab,
  pages: ReadonlySet<string> = WORKSPACE_PAGES,
): ActivityTab[] {
  const named = new Set(menu ?? []);
  return ACTIVITY_TABS.filter((t) => t.id === here || (named.has(t.area) && pages.has(t.area))).map((t) => t.id);
}

/** The address's query of the Runs tab: only the filters that are on. */
export function runsSearch(on: { state?: string | undefined; trigger?: string | undefined }): string {
  const q = new URLSearchParams();
  if (on.state) q.set("state", on.state);
  if (on.trigger) q.set("trigger", on.trigger);
  const text = q.toString();
  return text ? `?${text}` : "";
}
