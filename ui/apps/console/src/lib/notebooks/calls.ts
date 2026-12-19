// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The notebook page's calls. Control calls go to `platformd` with the
// cookie: the notebook session, tickets, presence. The notebook itself is read and saved on the kernel relay
// (`/k/notebooks/{file id}`, console origin) with a ticket as `Authorization: Bearer` and never the cookie.
import { api, ApiError, body, dataPlane } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";

export type NotebookSession = components["schemas"]["NotebookSession"];
export type Kernel = components["schemas"]["Kernel"];
export type NotebookTicket = components["schemas"]["NotebookTicket"];
export type Holder = components["schemas"]["NotebookHandover"]["holder"];
export type TicketRight = components["schemas"]["NotebookTicketRequest"]["right"];

/** A ticket lives 60 s; the page asks for a fresh one this often. */
export const TICKET_RENEW_MS = 45_000;

/** Codes the page tells apart. */
export const BEING_EDITED = "KRISHIV_NOTEBOOK_BEING_EDITED";
export const CHANGED = "KRISHIV_NOTEBOOK_CHANGED";
/** The notebook session ended with its compute: the page opens a new one. */
export const SESSION_RESTARTED = "KRISHIV_NOTEBOOK_SESSION_RESTARTED";
/** A clear asked while the cell runs or has messages not yet stored: offered again later. */
export const CELL_RUNNING = "KRISHIV_NOTEBOOK_CELL_RUNNING";

/** The server sends a general `code` (`conflict`) with the name in `class`; older answers put the name in `code`. */
export function isNamed(e: unknown, name: string): boolean {
  return e instanceof ApiError && (e.code === name || e.errorClass === name);
}

/** The person holding the editing row, from a 409 `KRISHIV_NOTEBOOK_BEING_EDITED`'s `details.holder`. */
export function holderOf(e: unknown): Holder | undefined {
  if (!(e instanceof ApiError) || !isNamed(e, BEING_EDITED)) return undefined;
  const h = (e.body?.details as { holder?: unknown } | undefined)?.holder;
  if (typeof h !== "object" || h === null) return undefined;
  const { id, name } = h as { id?: unknown; name?: unknown };
  return typeof id === "string" && typeof name === "string" ? { id, name } : undefined;
}

/** A save refused because the file changed since it was read (a stale `If-Match`): "Reload". */
export function isChanged(e: unknown): boolean {
  return isNamed(e, CHANGED) || (e instanceof ApiError && e.status === 412);
}

/** What a ticket request answers: the ticket, or (taking over) "ask again after `retryAfterMs`". */
export type TicketAnswer =
  { kind: "ticket"; ticket: NotebookTicket } | { kind: "handing-over"; retryAfterMs: number; holder: Holder };

export async function requestTicket(
  ws: string,
  req: { file_id: string; right: TicketRight; take_over?: boolean; kernel_id?: string },
): Promise<TicketAnswer> {
  const answer = await api.POST("/api/v1/w/{ws}/notebook-tickets", { params: { path: { ws } }, body: req });
  const data = body(answer);
  if (answer.response.status === 202) {
    const h = data as components["schemas"]["NotebookHandover"];
    return { kind: "handing-over", retryAfterMs: h.retry_after_ms, holder: h.holder };
  }
  return { kind: "ticket", ticket: data as NotebookTicket };
}

/**
 * The relay's read of a notebook: the file's place and version beside the `.ipynb` as JSON, cells with `outputs: []`,
 * and `stored_outputs` when the file carries outputs the page does not show by default.
 */
export type RelayNotebook = {
  file_id: string;
  volume: string;
  path: string;
  /** Sent back as `If-Match` by the next save; absent for an earlier version, which nothing may save over. */
  version_token?: string;
  /** An earlier version, or a notebook of a newer format than the relay writes. */
  read_only?: boolean;
  /** The file's size in bytes (the 16 MiB cap is on it). */
  size: number;
  stored_outputs?: boolean;
  /** Who wrote the version read and when; absent for an outside write. */
  written_by?: Holder;
  written_at?: string;
  notebook: unknown;
};

const relayPath = (file: string) => `/k/notebooks/${encodeURIComponent(file)}`;

/**
 * Reads the notebook; `embedded` asks for the outputs the file itself carries ("show them": a second
 * `GET …?embedded_outputs=true`, `read` right).
 */
export async function readRelayNotebook(file: string, ticket: string, embedded = false): Promise<RelayNotebook> {
  const res = await dataPlane(
    embedded ? `${relayPath(file)}?embedded_outputs=true` : relayPath(file),
    ticket,
    { method: "GET", headers: { Accept: "application/json" } },
    { scheme: "Bearer" },
  );
  return (await res.json()) as RelayNotebook;
}

/** Saves the page's `.ipynb` over the version `token` names; answers the new version's token. */
export async function saveRelayNotebook(file: string, ticket: string, text: string, token: string): Promise<string> {
  const res = await dataPlane(
    relayPath(file),
    ticket,
    {
      method: "PUT",
      body: text,
      headers: { "Content-Type": "application/x-ipynb+json", "If-Match": `"${token}"` },
    },
    { scheme: "Bearer" },
  );
  return ((await res.json()) as { version_token: string }).version_token;
}

/** The person's session for the notebook (idempotent per person and file); `compute` absent keeps the last one. */
export async function openSession(ws: string, file_id: string, compute?: string): Promise<NotebookSession> {
  return body(
    await api.POST("/api/v1/w/{ws}/notebook-sessions", {
      params: { path: { ws } },
      body: compute ? { file_id, compute } : { file_id },
    }),
  );
}

/** Moves the session to another compute (the kernel's temporary views and settings are gone). */
export async function switchCompute(ws: string, session: string, compute: string): Promise<NotebookSession> {
  return body(
    await api.PATCH("/api/v1/w/{ws}/notebook-sessions/{session}", {
      params: { path: { ws, session } },
      body: { compute },
    }),
  );
}

/** Gives up the person's editing row when the page goes; a failure is the row's 2 min lapse, never shown. */
export async function releasePresence(ws: string, file: string): Promise<void> {
  try {
    await api.DELETE("/api/v1/w/{ws}/notebook-presence/{file}", { params: { path: { ws, file } }, keepalive: true });
  } catch {
    // The row lapses by itself.
  }
}

/** The person's notebook session as it stands now: its kernels and their states (`kernel.state` is not on the stream yet). */
export async function readSession(ws: string, session: string): Promise<NotebookSession> {
  return body(await api.GET("/api/v1/w/{ws}/notebook-sessions/{session}", { params: { path: { ws, session } } }));
}

/** "Stop kernel": stops it now; outputs and the file are kept. */
export async function stopKernel(ws: string, session: string, kernel: string): Promise<void> {
  await api.POST("/api/v1/w/{ws}/notebook-sessions/{session}/kernels/{kernel}:stop", {
    params: { path: { ws, session, kernel } },
  });
}

/**
 * Starts the session's Python kernel through the relay (a `run` ticket; idempotent: a
 * running kernel of the language is answered). **The console's proposal** for the answer: the `Kernel` of the
 * session read, `starting` with its stage until it is `ready`.
 */
export async function startKernel(s: string, ticket: string): Promise<Kernel> {
  const res = await dataPlane(
    `/k/sessions/${encodeURIComponent(s)}/kernels`,
    ticket,
    { method: "POST", body: JSON.stringify({ language: "python" }), headers: { "Content-Type": "application/json" } },
    { scheme: "Bearer" },
  );
  return (await res.json()) as Kernel;
}

/**
 * One cell of the caller's stored outputs. A Python cell's object names its kernel, its execution's number and the
 * last message it covers; a SQL cell's has none of these, and a `state`.
 */
export interface StoredCell {
  cell_id: string;
  /** The kernel's execution, or the SQL cell's statement id. */
  execution: string;
  kernel?: string;
  kernel_no?: number;
  exec_no?: number;
  seq?: number;
  source_hash?: string;
  /** SQL cells only. */
  state?: "running" | "done";
  outputs: unknown[];
  lost?: boolean;
  too_large?: boolean;
  /** The condition of the next write of a SQL cell's output. */
  object_version: string;
}

export type KernelCell = StoredCell & Required<Pick<StoredCell, "kernel_no" | "exec_no" | "seq">>;

/** Whether a stored cell is a kernel's run, not a SQL cell's result. */
export const isKernelCell = (c: StoredCell): c is KernelCell =>
  c.state === undefined && c.kernel_no !== undefined && c.exec_no !== undefined && c.seq !== undefined;

export async function readOutputs(file: string, ticket: string, cell?: string): Promise<StoredCell[]> {
  const q = cell === undefined ? "" : `?cell=${encodeURIComponent(cell)}`;
  const res = await dataPlane(
    `${relayPath(file)}/outputs${q}`,
    ticket,
    { method: "GET", headers: { Accept: "application/json" } },
    { scheme: "Bearer" },
  );
  const doc = (await res.json()) as { cells?: StoredCell[] };
  return Array.isArray(doc.cells) ? doc.cells : [];
}

/** What the page stores of a SQL cell's run: once when it starts (`running`, no outputs), once when it ended. */
export interface SqlOutputWrite {
  /** The statement's id. */
  execution: string;
  source_hash: string;
  state: "running" | "done";
  outputs: unknown[];
  too_large?: boolean;
}

/** A write whose condition does not hold: the cell's stored object is another one. */
export const OUTPUT_CHANGED = "KRISHIV_NOTEBOOK_OUTPUT_CHANGED";
/** One cell's output is past the limit: stored again as `too_large`, without its rows. */
export const OUTPUT_TOO_LARGE = "KRISHIV_NOTEBOOK_OUTPUT_TOO_LARGE";

/**
 * Stores a SQL cell's output (a `run` ticket that names no kernel), over the object `version` names, or only where
 * there is none. Answers the new object's version.
 */
export async function writeSqlOutput(
  file: string,
  ticket: string,
  cell: string,
  output: SqlOutputWrite,
  version: string | undefined,
): Promise<string> {
  const res = await dataPlane(
    `${relayPath(file)}/outputs?cell=${encodeURIComponent(cell)}`,
    ticket,
    {
      method: "PUT",
      body: JSON.stringify(output),
      headers: {
        "Content-Type": "application/json",
        ...(version === undefined ? { "If-None-Match": "*" } : { "If-Match": `"${version}"` }),
      },
    },
    { scheme: "Bearer" },
  );
  return ((await res.json()) as { object_version: string }).object_version;
}

/**
 * "Clear outputs": the caller's stored outputs of one cell, or of every cell without `cell`.
 * Answers the cells left as they were because they run (`refused_cells` of the all-cells answer). One cell that runs
 * is refused with `409 KRISHIV_NOTEBOOK_CELL_RUNNING`; `platformd` away with `503 KRISHIV_NOTEBOOK_UNAVAILABLE`.
 */
export async function clearOutputs(file: string, ticket: string, cell?: string): Promise<string[]> {
  const q = cell === undefined ? "" : `?cell=${encodeURIComponent(cell)}`;
  const res = await dataPlane(`${relayPath(file)}/outputs${q}`, ticket, { method: "DELETE" }, { scheme: "Bearer" });
  if (cell !== undefined) return [];
  const doc = (await res.json().catch(() => ({}))) as { refused_cells?: unknown };
  return Array.isArray(doc.refused_cells) ? doc.refused_cells.filter((c): c is string => typeof c === "string") : [];
}

/** "Download with my outputs": the `.ipynb` with the caller's own outputs in it. */
export async function downloadWithMyOutputs(file: string, ticket: string): Promise<Blob> {
  const res = await dataPlane(
    `${relayPath(file)}:download?outputs=mine`,
    ticket,
    { method: "GET", headers: { Accept: "application/x-ipynb+json" } },
    { scheme: "Bearer" },
  );
  return res.blob();
}

/** The notebook's results snapshot as the relay answers it (`snapshot.ts` reads it); `undefined` when there is none. */
export async function readSnapshot(file: string, ticket: string): Promise<unknown> {
  try {
    const res = await dataPlane(
      `${relayPath(file)}:snapshot`,
      ticket,
      { method: "GET", headers: { Accept: "application/json" } },
      { scheme: "Bearer" },
    );
    return await res.json();
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) return undefined;
    throw e;
  }
}

/**
 * "Share results": copies the caller's stored outputs as the notebook's snapshot, in place of an earlier one (an
 * `edit` ticket). `403` when the person may not write the file or the workspace does not allow snapshots.
 */
export async function saveSnapshot(file: string, ticket: string): Promise<void> {
  await dataPlane(`${relayPath(file)}:snapshot`, ticket, { method: "PUT" }, { scheme: "Bearer" });
}

/** Turns the snapshot off (an `edit` ticket); one already off is as asked. */
export async function deleteSnapshot(file: string, ticket: string): Promise<void> {
  try {
    await dataPlane(`${relayPath(file)}:snapshot`, ticket, { method: "DELETE" }, { scheme: "Bearer" });
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 404)) throw e;
  }
}

export type FileVersion = components["schemas"]["FileVersionEntry"];

/** A restore over a head that moved since the page read it (catalog: `409`, class `KRISHIV_FILE_CHANGED`). */
export const FILE_CHANGED = "KRISHIV_FILE_CHANGED";
/** A version whose bytes are no longer kept (`409`, never `404`). */
export const VERSION_GONE = "KRISHIV_FILE_VERSION_GONE";

/**
 * The notebook's kept versions, newest first (the catalog's `list_file_versions`). `next` is the
 * next page's token. Volume and path go as one segment each.
 */
export async function listVersions(
  ws: string,
  vol: string,
  path: string,
  pageToken?: string,
): Promise<{ versions: FileVersion[]; next?: string }> {
  const page = body(
    await api.GET("/api/v1/w/{ws}/volumes/{vol}/files/{path}/versions", {
      params: { path: { ws, vol, path }, query: pageToken ? { page_token: pageToken } : {} },
    }),
  );
  return { versions: page.versions, next: page.next_page_token };
}

/**
 * An earlier version's notebook through the relay (a `read` ticket): the head read's JSON with `read_only: true` and
 * no `version_token`.
 */
export async function readVersion(file: string, ticket: string, version: string): Promise<RelayNotebook> {
  const res = await dataPlane(
    `${relayPath(file)}?version=${encodeURIComponent(version)}`,
    ticket,
    { method: "GET", headers: { Accept: "application/json" } },
    { scheme: "Bearer" },
  );
  return (await res.json()) as RelayNotebook;
}

/**
 * "Restore this version": its bytes become a new head (the old head stays a kept version). `ifVersion` is the head's
 * token as the page last read or saved it; a stale one is `409 KRISHIV_FILE_CHANGED`.
 */
export async function restoreVersion(
  ws: string,
  vol: string,
  path: string,
  version: string,
  ifVersion: string,
): Promise<string> {
  const entry = body(
    await api.POST("/api/v1/w/{ws}/volumes/{vol}/files/{path}:restore", {
      params: { path: { ws, vol, path } },
      body: { version, if_version: ifVersion },
    }),
  );
  return entry.version;
}
