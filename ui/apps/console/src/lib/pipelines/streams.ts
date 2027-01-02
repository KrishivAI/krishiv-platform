// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The tables that a pipeline reads live: how each stands, what stopped it, and its two dangerous ends. A word of the
// server that this console does not know is shown as it is.
import { api, ApiError, body } from "#lib/api/client.ts";
import { WATCH_POLL_MS } from "#lib/api/live.svelte.ts";
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/pipelines-streams.ts";
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import { pipelinesKey } from "./queries.ts";

type Schemas = components["schemas"];
export type Stream = Schemas["IngestStream"];
export type StreamEvent = Schemas["IngestEvent"];
export type Resync = Schemas["ResyncRequest"];

const STATES: Readonly<Record<string, { tone: Tone; text: () => string }>> = {
  pending: { tone: "plain", text: m.statePending },
  snapshotting: { tone: "info", text: m.stateSnapshotting },
  streaming: { tone: "ok", text: m.stateStreaming },
  paused: { tone: "plain", text: m.statePaused },
  degraded: { tone: "warn", text: m.stateDegraded },
  failed: { tone: "err", text: m.stateFailed },
  resync_pending: { tone: "info", text: m.stateResyncPending },
  resyncing: { tone: "info", text: m.stateResyncing },
  removed: { tone: "plain", text: m.stateRemoved },
};
const known = (state: string) => (Object.hasOwn(STATES, state) ? STATES[state] : undefined);

export const streamStateText = (state: string): string => known(state)?.text() ?? state;
export const streamStateTone = (state: string): Tone => known(state)?.tone ?? "plain";

/** What a person should know of a state that is no error. */
export function streamNote(s: Stream): string | undefined {
  switch (s.state) {
    case "pending":
      return m.notePending();
    case "snapshotting":
    case "resyncing":
      return m.noteCopying();
    case "resync_pending":
      return m.noteResyncPending();
    case "paused":
      return m.notePaused();
    case "removed":
      return m.noteRemoved({ table: s.target_table });
    default:
      return undefined;
  }
}

const LOST = "KRISHIV_CDC_SLOT_LOST";
const ORPHANED = "KRISHIV_CDC_SLOT_ORPHANED";
const ERRORS: Readonly<Record<string, () => string>> = {
  [LOST]: m.errorLost,
  [ORPHANED]: m.errorOrphaned,
  KRISHIV_CDC_SLOT_IN_USE: m.errorInUse,
  KRISHIV_INGEST_STREAM_FAILED: m.errorUnsaid,
};
/** Why a stream stopped, as a sentence; the class itself stands beside it. */
export const streamErrorText = (errorClass: string): string =>
  (Object.hasOwn(ERRORS, errorClass) ? ERRORS[errorClass]?.() : undefined) ?? m.errorOther();
export const isOrphaned = (s: Stream): boolean => s.last_error?.class === ORPHANED;

/** The failed or troubled table that makes its source keep the most log while other tables read through the same
 * connection. A lost slot keeps nothing. */
export function holdsTheLog(streams: readonly Stream[]): Stream | undefined {
  return streams
    .filter(
      (s) =>
        (s.state === "failed" || s.state === "degraded") &&
        s.last_error?.class !== LOST &&
        (s.lag_bytes ?? 0) > 0 &&
        streams.some((other) => other.id !== s.id && other.connection_id === s.connection_id),
    )
    .toSorted((a, b) => (b.lag_bytes ?? 0) - (a.lag_bytes ?? 0))[0];
}

/** Whether the table can be copied again: one that began without a copy has nothing to go back to. */
export const copiesAgain = (s: Stream): boolean =>
  s.mode !== "changes" && !s.pending_resync_id && !["removed", "resync_pending", "resyncing"].includes(s.state);

/** How long something lasts or lags, in its largest whole unit. */
export function roughTime(seconds: number, locale: string): string {
  const s = Math.max(0, Math.floor(seconds));
  const [value, unit] =
    s < 60
      ? [s, "second"]
      : s < 3_600
        ? [Math.floor(s / 60), "minute"]
        : s < 172_800
          ? [Math.floor(s / 3_600), "hour"]
          : [Math.floor(s / 86_400), "day"];
  return new Intl.NumberFormat(locale, { style: "unit", unit, unitDisplay: "long" }).format(value);
}

/** What is wrong with a typed reason. The server trims it and counts characters, not UTF-16 units. */
export function reasonProblem(reason: string): string | undefined {
  const said = reason.trim();
  if (said === "") return m.reasonMissing();
  return [...said].length > 500 ? m.reasonLong() : undefined;
}

export function eventText(e: StreamEvent): string {
  switch (e.kind) {
    case "created":
      return m.eventCreated();
    case "state":
      return e.after ? m.eventState({ state: streamStateText(e.after) }) : e.kind;
    case "detached":
      return m.eventDetached();
    case "unpublished":
      return m.eventUnpublished();
    default:
      return e.kind;
  }
}

/** The parts of a pipeline's address that belong to one of its tabs. */
export const TAB_PARTS = ["version", "dataset", "stream"] as const;

/** The address of one table of the pipeline page that is open. */
export function streamHref(url: { pathname: string; search: string }, stream: string): string {
  const to = new URLSearchParams(url.search);
  for (const part of TAB_PARTS) to.delete(part);
  to.set("tab", "streams");
  to.set("stream", stream);
  return `${url.pathname}?${to.toString()}`;
}

const MOVING = ["pending", "snapshotting", "resync_pending", "resyncing"];
const pollMs = (streams: readonly Stream[]): number =>
  streams.some((s) => MOVING.includes(s.state)) ? LIVE_POLL_MS : WATCH_POLL_MS;

/** What the server lists a pipeline's tables by: its id, also where the address of the page has its name. None before the
 *  pipeline is read, and none once it is deleted. */
export const listedBy = (p: Pick<Schemas["Pipeline"], "id" | "deleted_at"> | undefined): string | undefined =>
  p && !p.deleted_at ? p.id : undefined;

const streamsKey = (ws: string, pipeline: string) => [...pipelinesKey(ws), pipeline, "streams"] as const;

const streamsPage = async (ws: string, pipeline: string, state?: string, token?: string) =>
  body(
    await api.GET("/api/v1/w/{ws}/ingest/streams", {
      params: {
        path: { ws },
        query: {
          pipeline_id: pipeline,
          page_size: 100,
          ...(state ? { state } : {}),
          ...(token ? { page_token: token } : {}),
        },
      },
    }),
  );

/** The tables a pipeline reads, or with `removed` those it read once. A short page may have a next one. */
export const streamsQuery = (ws: string, pipeline: string, removed = false) => ({
  queryKey: [...streamsKey(ws, pipeline), removed ? "removed" : "read"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) => {
    const at = Date.now();
    return { ...(await streamsPage(ws, pipeline, removed ? "removed" : undefined, pageParam)), at };
  },
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
  refetchInterval: (q: { state: { data?: { pages: { items: Stream[] }[] } } }) =>
    removed ? (false as const) : pollMs(q.state.data?.pages.flatMap((p) => p.items) ?? []),
});

/** Every table that gets no more changes until a person does something, as `listAnswers` gives them. Asked for on its
 *  own: the list is read page by page, and one that stopped can stand on any of them. */
export const stoppedQuery = (ws: string, pipeline: string) => ({
  queryKey: [...streamsKey(ws, pipeline), "failed"] as const,
  queryFn: async (): Promise<Answer[]> => {
    const pages: Page[] = [];
    let token: string | undefined;
    do {
      const at = Date.now();
      try {
        const page = await streamsPage(ws, pipeline, "failed", token);
        pages.push({ ...page, at });
        token = page.next_page_token ?? undefined;
      } catch (error) {
        // A server in trouble on a later page does not hide what was found before. Any refusal goes on: the session
        // can have ended, or the right to read this.
        const none = pages.every((p) => p.items.length === 0);
        if (none || (error instanceof ApiError && error.status < 500 && error.status !== 429)) throw error;
        break;
      }
    } while (token);
    return listAnswers(pages);
  },
  refetchInterval: WATCH_POLL_MS,
});

/** What the server said of a pipeline's tables, when it was asked, and whether that was all of them. */
export interface Answer {
  streams: readonly Stream[];
  complete: boolean;
  at: number;
}

interface Page {
  items: readonly Stream[];
  next_page_token?: string | null;
  at: number;
}

/** A list, or the search for the stopped tables, as far as it was read, oldest first. Each page counts from when it was read; that no other table has stopped
 *  is known only once the list was read to its end, and from when its oldest page was read. */
export function listAnswers(pages: readonly Page[] = []): Answer[] {
  const read = pages.map((p) => ({ streams: p.items, complete: false, at: p.at }));
  const whole = pages.length > 0 && !pages.at(-1)?.next_page_token;
  return whole ? [{ streams: [], complete: true, at: Math.min(...pages.map((p) => p.at)) }, ...read] : read;
}

/** Whether the stopped tables are all known. Of a question whose last try failed the answer is `stale`. A search that
 *  broke off may have missed some that stopped after the list was read, or at the same time: there `stoppedIn` believes
 *  the search. */
export function allKnown(
  list: readonly Answer[],
  stale: boolean,
  asked: readonly Answer[] | undefined,
  askedStale: boolean,
) {
  const searched = asked?.some((a) => a.complete) === true;
  if (searched && !askedStale) return true;
  const whole = list.find((a) => a.complete);
  return whole !== undefined && !stale && (asked === undefined || searched || asked.every((a) => a.at < whole.at));
}

/** The stopped tables by all answers. A newer one wins for each table it names, and a complete one also for those it
 *  does not name: they have not stopped. Of two that are as old the later argument wins. */
export function stoppedIn(...answers: readonly (Answer | undefined)[]): Stream[] {
  const stopped = new Map<string, Stream>();
  for (const a of answers.filter((a) => a !== undefined).toSorted((x, y) => x.at - y.at)) {
    if (a.complete) stopped.clear();
    for (const s of a.streams)
      if (s.state === "failed") stopped.set(s.id, s);
      else stopped.delete(s.id);
  }
  return [...stopped.values()];
}

export const streamQuery = (ws: string, pipeline: string, stream: string) => ({
  queryKey: [...streamsKey(ws, pipeline), "one", stream] as const,
  queryFn: async (): Promise<Stream> =>
    body(await api.GET("/api/v1/w/{ws}/ingest/streams/{stream}", { params: { path: { ws, stream } } })),
  refetchInterval: (q: { state: { data?: Stream } }) => pollMs(q.state.data ? [q.state.data] : []),
});

/** What happened to a table, newest first. `state` is how it stands: another one means that something happened. */
export const streamEventsQuery = (ws: string, pipeline: string, stream: string) => ({
  queryKey: [...streamsKey(ws, pipeline), "one", stream, "events"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/ingest/streams/{stream}/events", {
        params: { path: { ws, stream }, query: { page_size: 50, ...(pageParam ? { page_token: pageParam } : {}) } },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

type Key = { "Idempotency-Key": string };

/** Asks what copying a table again costs. Nothing changes until `confirmResync`. */
export const askResync = async (ws: string, stream: string, reason: string, headers: Key): Promise<Resync> =>
  body(
    await api.POST("/api/v1/w/{ws}/ingest/streams/{stream}:resync", {
      params: { path: { ws, stream } },
      headers,
      body: { reason },
    }),
  );

/** Empties the target table and copies it again. */
export const confirmResync = async (ws: string, resync: string, table: string, headers: Key): Promise<Resync> =>
  body(
    await api.POST("/api/v1/w/{ws}/resync-requests/{resync}:confirm", {
      params: { path: { ws, resync } },
      headers,
      body: { table_name: table },
    }),
  );

export const detachStream = async (ws: string, s: Stream, reason: string, headers: Key): Promise<Stream> =>
  body(
    await api.POST("/api/v1/w/{ws}/ingest/streams/{stream}:detach", {
      params: { path: { ws, stream: s.id } },
      headers,
      body: { source_object: s.source_object, reason },
    }),
  );
