// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Webhooks page's rules: the events it offers, what a form may send, what a refusal means, and how a webhook's
// state reads.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/webhooks.ts";

export type Webhook = components["schemas"]["Webhook"];
export type NewWebhook = components["schemas"]["NewWebhook"];
export type CreatedWebhook = components["schemas"]["CreatedWebhook"];
export type WebhookChange = components["schemas"]["WebhookChange"];

export const URL_MAX = 2048;
export const EVENTS_MAX = 100;
const EVENT_MAX = 100;

/** The events the server sends today, in the form's order. A webhook may name others: the form keeps those as text. */
export const GROUPS: readonly { title: () => string; events: readonly (readonly [string, () => string])[] }[] = [
  {
    title: m.groupRuns,
    events: [
      ["run.state", m.evRunState],
      ["task_attempt.state", m.evTaskAttemptState],
      ["query.state", m.evQueryState],
      ["kernel.state", m.evKernelState],
      ["compute.log_writer_lost", m.evLogWriterLost],
    ],
  },
  {
    title: m.groupData,
    events: [
      ["table.committed", m.evTableCommitted],
      ["object.created", m.evObjectCreated],
      ["object.altered", m.evObjectAltered],
      ["object.renamed", m.evObjectRenamed],
      ["object.dropped", m.evObjectDropped],
      ["object.undropped", m.evObjectUndropped],
      ["object.purged", m.evObjectPurged],
      ["schema.created", m.evSchemaCreated],
      ["catalog.created", m.evCatalogCreated],
      ["branch.created", m.evBranchCreated],
    ],
  },
  {
    title: m.groupAccess,
    events: [
      ["grant.changed", m.evGrantChanged],
      ["grant.revoked", m.evGrantRevoked],
      ["role.changed", m.evRoleChanged],
      ["workspace_setting.set", m.evSettingSet],
    ],
  },
];
const KNOWN: ReadonlySet<string> = new Set(GROUPS.flatMap((g) => g.events.map(([type]) => type)));

export interface Draft {
  name: string;
  url: string;
  /** The ticked events of `GROUPS`. */
  events: string[];
  /** Any other event types, as typed. */
  other: string;
}
export type Field = keyof Draft;

export function draftOf(webhook?: Webhook): Draft {
  const events = webhook?.events ?? [];
  return {
    name: webhook?.name ?? "",
    url: webhook?.url ?? "",
    events: events.filter((e) => KNOWN.has(e)),
    other: events.filter((e) => !KNOWN.has(e)).join(" "),
  };
}

const typed = (other: string) => other.split(/[\s,]+/).filter(Boolean);

/** Every event type the form names, each once. */
export const eventsOf = (d: Draft): string[] => [...new Set([...d.events, ...typed(d.other)])];

export function urlProblem(text: string): string | undefined {
  const url = text.trim();
  if (url === "") return m.urlRequired();
  if (url.length > URL_MAX) return m.urlTooLong();
  if (!/^https:\/\//i.test(url) || !URL.canParse(url)) return m.urlShape();
  const { username, password } = new URL(url);
  return username || password ? m.urlUser() : undefined;
}

/** What is wrong with the form before it is sent; the server checks everything again. */
export function problems(d: Draft): Partial<Record<Field, string>> {
  const out: Partial<Record<Field, string>> = {};
  const name = d.name.trim();
  if (name === "") out.name = m.nameRequired();
  else if (!/^[A-Za-z][A-Za-z0-9_-]{0,62}$/.test(name)) out.name = m.nameShape();
  const url = urlProblem(d.url);
  if (url) out.url = url;
  const bad = typed(d.other).find((e) => e.length > EVENT_MAX || !/^[a-z0-9_]+(\.[a-z0-9_]+)+$/.test(e));
  if (bad) out.other = m.otherShape({ type: bad });
  const count = eventsOf(d).length;
  if (count === 0) out.events = m.eventsRequired();
  else if (count > EVENTS_MAX) out.events = m.eventsTooMany();
  return out;
}

export const bodyOf = (d: Draft): NewWebhook => ({ name: d.name.trim(), url: d.url.trim(), events: eventsOf(d) });

/** Why the server refused the form, in the page's words; `stale`: the form is based on an older version. */
export function refusal(error: unknown, isNew: boolean, name: string): { text: string; stale: boolean } {
  const say = (text: string) => ({ text, stale: false });
  // The server's own word for "no store for the secret"; a gateway's 503 does not carry it.
  if (isNew && error instanceof ApiError && error.status === 503 && error.code === "unavailable")
    return say(m.noStore());
  // A lost answer, or a gateway's error, does not say what the server did with the request.
  if (!(error instanceof ApiError) || error.status >= 500) return say(isNew ? m.lostCreate() : m.lostChange({ name }));
  if (error.status === 412) return { text: m.changedMeanwhile({ name }), stale: true };
  if (error.status === 409) return say(m.nameTaken({ name }));
  if (error.status === 403) return say(m.mayNot());
  if (error.status === 404 && !isNew) return say(m.gone({ name }));
  return say(m.notSaved({ reason: error.message }));
}

/** Why Pause, Resume, Take over or Delete did not happen. */
export function notDone(error: unknown, name: string): string {
  if (!(error instanceof ApiError) || error.status >= 500) return m.lostChange({ name });
  if (error.status === 412) return m.changedTryAgain({ name });
  if (error.status === 403) return m.mayNot();
  if (error.status === 404) return m.gone({ name });
  return m.notDone({ name, reason: error.message });
}

/** The state in words, its badge, and why the server stopped the webhook; a word this console does not know is kept. */
export function stateOf(w: Pick<Webhook, "state" | "state_reason">): { text: string; badge: string; why?: string } {
  const why = w.state === "active" ? undefined : reasonText(w.state_reason);
  if (w.state === "active") return { text: m.stateActive(), badge: "k-badge--ok" };
  if (w.state === "paused") return { text: m.statePaused(), badge: why ? "k-badge--warn" : "", why };
  if (w.state === "failing") return { text: m.stateFailing(), badge: "k-badge--err", why };
  return { text: m.stateOther({ state: w.state }), badge: "", why };
}

function reasonText(reason: string | null | undefined): string | undefined {
  if (!reason) return undefined;
  if (reason === "owner_gone") return m.reasonOwner();
  if (reason === "retries_exhausted") return m.reasonRetries();
  return m.reasonOther({ reason });
}

export const accepted = (status: number | null | undefined): boolean => !!status && status >= 200 && status < 300;
