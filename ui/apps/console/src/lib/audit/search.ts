// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The address of an audit search. It has no messages, so a page that only links to a search does not load the trail's.

export const TIMES = ["1h", "24h", "today", "7d", "30d", "dates"] as const;
export type AuditTime = (typeof TIMES)[number];

/** A search as the form holds it; "" is "not set". `from` and `to` are days (`2026-12-01`), used with `dates`. */
export type AuditFilters = {
  principal: string;
  actor: string;
  action: string;
  object_kind: string;
  object_id: string;
  outcome: string;
  time: AuditTime;
  from: string;
  to: string;
};

export const NO_FILTERS: AuditFilters = {
  principal: "",
  actor: "",
  action: "",
  object_kind: "",
  object_id: "",
  outcome: "",
  time: "7d",
  from: "",
  to: "",
};

export const TEXT = ["principal", "actor", "action", "object_kind", "object_id", "outcome"] as const;

export function filtersOf(search: Pick<URLSearchParams, "get">): AuditFilters {
  const f = { ...NO_FILTERS };
  for (const k of TEXT) f[k] = (search.get(k) ?? "").trim();
  const time = search.get("time");
  f.time = TIMES.find((t) => t === time) ?? NO_FILTERS.time;
  if (f.time === "dates") {
    f.from = search.get("from") ?? "";
    f.to = search.get("to") ?? "";
  }
  return f;
}

/** The address's query string (`?…`, or "" for the default search). */
export function searchOf(f: AuditFilters): string {
  const q = new URLSearchParams();
  for (const k of TEXT) if (f[k].trim()) q.set(k, f[k].trim());
  if (f.time !== NO_FILTERS.time) q.set("time", f.time);
  if (f.time === "dates") {
    if (f.from) q.set("from", f.from);
    if (f.to) q.set("to", f.to);
  }
  const s = q.toString();
  return s ? `?${s}` : "";
}

/** A search's address on a page that has parameters of its own (`keep`), with the open record if there is one. */
export function addressOf(path: string, search: string, keep: Record<string, string>, record = ""): string {
  const q = new URLSearchParams(keep);
  for (const [k, v] of new URLSearchParams(search)) q.set(k, v);
  if (record) q.set("record", record);
  const s = q.toString();
  return s ? `${path}?${s}` : path;
}

/** One object's history: the search any object's page may link to. */
export function objectHistory(kind: string, id: string): AuditFilters {
  return { ...NO_FILTERS, object_kind: kind, object_id: id, time: "30d" };
}
