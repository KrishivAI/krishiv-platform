// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The rules of the mail server's form. The stored password belongs to one host, port and user name: with another, the
// server wants it again, so that it is never sent to a server it was not typed for.
import type { components } from "#lib/api/schema.gen.ts";
import type { ApiError } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/mail.ts";
import type { MailServer } from "./query.ts";

export const MAIL_FIELDS = ["host", "port", "encryption", "username", "password", "from_address", "from_name"] as const;
export type MailField = (typeof MAIL_FIELDS)[number];
export type MailValues = Record<MailField, string>;
export type MailProblems = Partial<Record<MailField, string>>;
export type NewMailServer = components["schemas"]["NewMailServer"];

export const PORTS = ["587", "465", "25", "2525"];
export const ENCRYPTIONS = ["starttls", "tls", "none"];

export function encryptionWord(value: string): string {
  if (value === "starttls") return m.starttls();
  if (value === "tls") return m.tls();
  return value === "none" ? m.none() : value;
}

/** What the form shows before anything is typed; the password is never sent back. */
export const savedValues = (saved: MailServer | null): MailValues => ({
  host: saved?.host ?? "",
  port: String(saved?.port ?? 587),
  encryption: saved?.encryption ?? "starttls",
  username: saved?.username ?? "",
  password: "",
  from_address: saved?.from_address ?? "",
  from_name: saved?.from_name ?? "",
});

/** The host as the server stores it. */
const hostOf = (host: string): string => host.trim().replace(/\.$/, "").toLowerCase();

/** What a password is for. */
export type Place = Pick<MailValues, "host" | "port" | "username">;
export const placeOf = ({ host, port, username }: MailValues): Place => ({ host, port, username });
/** Whether a password typed for `a` would reach the same server, as the same user, with the form at `b`. */
export const samePlace = (a: Place, b: Place): boolean =>
  hostOf(a.host) === hostOf(b.host) && a.port === b.port && a.username.trim() === b.username.trim();

/** What the stored password belongs to, when that is no longer what the form says; `undefined` while it still fits. */
function movedFrom(saved: MailServer, v: MailValues): string | undefined {
  if (hostOf(v.host) !== hostOf(saved.host)) return saved.host;
  if (v.username.trim() !== (saved.username ?? "")) return saved.username ?? saved.host;
  return v.port === String(saved.port) ? undefined : `${saved.host}:${saved.port}`;
}

/** Whether an empty password keeps the stored one. */
export const keepsPassword = (saved: MailServer | null, v: MailValues): boolean =>
  Boolean(saved?.has_password) && saved !== null && movedFrom(saved, v) === undefined;

/** What is said while typing: a field may be wrong because of another one. */
export function liveProblems(saved: MailServer | null, v: MailValues): MailProblems {
  const out: MailProblems = {};
  if (v.username.trim() === "") return out;
  if (v.encryption === "none") out.encryption = m.noneWithUser();
  const of = saved?.has_password && v.password === "" ? movedFrom(saved, v) : undefined;
  if (of !== undefined) out.password = m.passwordAgain({ of });
  return out;
}

/** Everything that keeps the form from being sent. */
export function problemsOf(saved: MailServer | null, v: MailValues): MailProblems {
  const out = liveProblems(saved, v);
  if (v.host.trim() === "") out.host = m.hostRequired();
  if (v.username.trim() === "") {
    if (v.password !== "") out.username = m.usernameRequired();
  } else if (v.password === "" && !saved?.has_password) out.password = m.passwordRequired();
  // Only what is surely no address: the server decides the rest.
  if (!/^[\x21-\x7e]+@[\x21-\x7e]+$/.test(v.from_address.trim())) out.from_address = m.fromAddressBad();
  if (v.from_name.trim().length > 200) out.from_name = m.fromNameLong();
  return out;
}

export function toSend(v: MailValues): NewMailServer {
  const username = v.username.trim();
  return {
    host: v.host.trim(),
    port: Number(v.port) as NewMailServer["port"],
    encryption: v.encryption as NewMailServer["encryption"],
    from_address: v.from_address.trim(),
    from_name: v.from_name.trim(),
    ...(username && { username }),
    // Left out, the stored one is kept.
    ...(username && v.password && { password: v.password }),
  };
}

/** The fields a `400` names, in the console's words where it has them. */
export function refusedFields(error: ApiError, v: MailValues): MailProblems {
  const details: unknown = error.body?.details;
  if (!Array.isArray(details)) return {};
  const out: MailProblems = {};
  for (const one of details as unknown[]) {
    const { field, problem } = (one ?? {}) as { field?: unknown; problem?: unknown };
    const at = MAIL_FIELDS.find((f) => f === field);
    if (!at || typeof problem !== "string") continue;
    if (at === "host") out.host = m.hostBad();
    else if (at === "from_address") out.from_address = m.fromAddressBad();
    else if (at === "encryption" && v.encryption === "none") out.encryption = m.noneRefused();
    else out[at] = m.fieldRefused({ problem });
  }
  return out;
}
