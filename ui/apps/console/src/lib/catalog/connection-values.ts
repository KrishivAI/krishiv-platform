// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The form of a connection, made from its connector's manifest: its values, what may be sent, and the bodies of a
// create and a change. Values are flat, under the names the server gives a refused field (`name`, `options.<field>`,
// `secret_refs.<slot>`), so its answer lands on the field without a table of its own. Only forms load this file; what
// every page says of a connection is in `connectors.ts`.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/connectors.ts";
import * as x from "#lib/i18n/gen/external.ts";
import {
  fieldLabel,
  optionsOf,
  text,
  type Manifest,
  type ManifestField,
  type Option,
  type Problems,
  type Values,
} from "./connectors.ts";
import type { Connection } from "./external.ts";

type Schemas = components["schemas"];

const MAX_NAME = 255;
const MAX_SERVERS = 16;

const SECRETS: Partial<Record<string, () => string>> = {
  password: m.secretPassword,
  replication_password: m.secretReplication,
  credential: m.secretCredential,
};
export const secretLabel = (slot: string): string => SECRETS[slot]?.() ?? m.secretOther({ slot });

export const optionKey = (name: string): string => `options.${name}`;
export const secretKey = (slot: string): string => `secret_refs.${slot}`;

/** The label of a form key, for a message that names it. */
export function keyLabel(kind: string, key: string): string {
  if (key.startsWith("options.")) return fieldLabel(kind, key.slice("options.".length));
  if (key.startsWith("secret_refs.")) return secretLabel(key.slice("secret_refs.".length));
  return x.fieldName();
}

/** The fields a person can set. A fixed one has only one value. */
export const openFields = (manifest: Manifest): ManifestField[] => manifest.fields.filter((f) => !f.fixed);
/** A field of a group (`read.…`) waits under More options, and so do certificates, which few servers need. */
export const isMore = (field: ManifestField): boolean =>
  (field.name.includes(".") || isCertificates(field)) && !field.required;
/** Certificates are text of many lines. The type is a plain string here, as in `fieldProblem`. */
export const isCertificates = (field: ManifestField): boolean => (field.type as string) === "certificates";

/** What only a client with a secret of its own has, for a catalog's sign-in. */
const OF_CLIENT = ["client_id", "scope", "token_uri"];
const withClient = (values: Values) => values[optionKey("auth")] === "oauth2_client_credentials";
/** Whether the values leave no use for a field. The server refuses one that is set all the same. */
export const isIdle = (manifest: Manifest, name: string, values: Values): boolean =>
  manifest.kind === "iceberg_rest" && OF_CLIENT.includes(name) && !withClient(values);
/** The values without what a field of no use still holds: it stays in the form, for a choice that is taken back. */
const used = (manifest: Manifest, values: Values): Values =>
  Object.fromEntries(
    Object.entries(values).map(([key, value]) => [
      key,
      isIdle(manifest, key.slice(optionKey("").length), values) ? "" : value,
    ]),
  );

/** The form of a new connection: every default filled in. */
export function initialValues(manifest: Manifest): Values {
  const values: Values = { name: "" };
  for (const f of openFields(manifest)) values[optionKey(f.name)] = text(f.default as Option);
  for (const s of manifest.secrets) values[secretKey(s.name)] = "";
  return values;
}

/** The form of a saved connection. Its secrets are replaced one at a time and are no part of it. */
export function savedValues(manifest: Manifest, connection: Connection): Values {
  const options = optionsOf(connection);
  const values: Values = { name: connection.name };
  for (const f of openFields(manifest)) values[optionKey(f.name)] = text(options[f.name] ?? (f.default as Option));
  return values;
}

/** A pasted URL is refused whole: it may hold a password. An IPv6 address has more than one colon. */
const badHost = (host: string): boolean => /[\s/@?]/.test(host) || /^[^:]*:\d*$/.test(host);

function badServer(server: string): boolean {
  const at = server.lastIndexOf(":");
  const host = server.slice(0, at);
  const port = server.slice(at + 1);
  const bare = host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host;
  if (at < 1 || bare === "" || /[\s/@?]/.test(bare) || (bare === host && host.includes(":"))) return true;
  return !/^\d{1,5}$/.test(port) || Number(port) < 1 || Number(port) > 65535;
}

/** Certificates and nothing else: a private key that was pasted with them never leaves the browser. */
const CERTIFICATES = /^(?:-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----\s*)+$/;

const MISSING: Partial<Record<string, () => string>> = {
  host: x.needHost,
  database: x.needDatabase,
  user: x.needUser,
  bootstrap_servers: m.needBootstrap,
};

/** An address is refused here when it may hold a password, as a host is. */
const badUrl = (url: string): boolean => !/^https:\/\/[^\s/@?#]+(?:\/[^\s@?#]*)?$/i.test(url);

function fieldProblem(field: ManifestField, value: string): string | undefined {
  if (value === "") return field.required ? (MISSING[field.name] ?? m.needField)() : undefined;
  if (field.max_length && [...value].length > field.max_length) return m.tooLong({ n: String(field.max_length) });
  // The type is a plain string here: a server newer than the console may have more of them.
  switch (field.type as string) {
    case "host":
      return badHost(value) ? (field.name === "host" ? x.needHost() : m.badHost()) : undefined;
    case "url":
      return badUrl(value) ? m.badUri() : undefined;
    case "servers": {
      const servers = value.split(",").map((s) => s.trim());
      if (servers.some(badServer)) return m.badServers();
      return servers.length > MAX_SERVERS ? m.manyServers({ n: String(MAX_SERVERS) }) : undefined;
    }
    case "certificates":
      return CERTIFICATES.test(value) ? undefined : m.badCertificates();
    case "integer": {
      const min = field.minimum ?? 0;
      const max = field.maximum ?? Number.MAX_SAFE_INTEGER;
      const good = /^\d{1,16}$/.test(value) && Number(value) >= min && Number(value) <= max;
      return good ? undefined : m.badNumber({ min: String(min), max: String(max) });
    }
    default:
      return undefined;
  }
}

/** What cannot be sent as typed, under the form's keys and in its order. A form without secrets asks for none. */
export function formProblems(manifest: Manifest, typed: Values): Problems {
  const values = used(manifest, typed);
  const problems: Problems = {};
  const name = (values.name ?? "").trim();
  if (name === "") problems.name = x.needName();
  else if ([...name].length > MAX_NAME) problems.name = m.tooLong({ n: String(MAX_NAME) });
  for (const f of openFields(manifest)) {
    const problem = fieldProblem(f, (values[optionKey(f.name)] ?? "").trim());
    if (problem) problems[optionKey(f.name)] = problem;
    // The public authorities sign for any host, so without the host's name they prove nothing.
    else if (f.name === "tls_ca" && values[optionKey("tls")] === "verify-ca" && !values[optionKey("tls_ca")]?.trim())
      problems[optionKey(f.name)] = m.needTlsCa();
    else if (f.name === "client_id" && withClient(values) && !values[optionKey(f.name)]?.trim())
      problems[optionKey(f.name)] = m.needField();
  }
  for (const s of manifest.secrets) {
    const value = values[secretKey(s.name)];
    if (s.required && value !== undefined && value.trim() === "") problems[secretKey(s.name)] = x.needSecret();
  }
  return problems;
}

function typed(field: ManifestField, value: string): Option {
  if (field.type === "integer") return Number(value);
  if (field.type === "boolean") return value === "true";
  return value;
}

/** Only what differs from the connector's default is sent, so a later default reaches the connection too. */
export function createBody(manifest: Manifest, form: Values): Schemas["CreateConnection"] {
  const values = used(manifest, form);
  const options: Record<string, Option> = {};
  for (const f of openFields(manifest)) {
    const value = (values[optionKey(f.name)] ?? "").trim();
    if (value !== "" && (f.required || value !== text(f.default as Option))) options[f.name] = typed(f, value);
  }
  const secret_refs: Record<string, string> = {};
  for (const s of manifest.secrets) {
    const value = (values[secretKey(s.name)] ?? "").trim();
    if (value !== "") secret_refs[s.name] = value;
  }
  return {
    name: (values.name ?? "").trim(),
    kind: manifest.kind,
    options: options as unknown as Schemas["CreateConnection"]["options"],
    secret_refs,
  };
}

/** The keys whose value differs, in the form's order. */
export const changedKeys = (before: Values, after: Values): string[] =>
  Object.keys(after).filter((k) => (after[k] ?? "").trim() !== (before[k] ?? "").trim());

/** Only what the person changed. An emptied option goes back to the connector's default. */
export function patchBody(manifest: Manifest, before: Values, form: Values): Schemas["UpdateConnection"] {
  const after = used(manifest, form);
  const changed = new Set(changedKeys(before, after));
  const patch: Schemas["UpdateConnection"] = {};
  if (changed.has("name")) patch.name = (after.name ?? "").trim();
  const options: Record<string, Option> = {};
  for (const f of openFields(manifest)) {
    const key = optionKey(f.name);
    const value = (after[key] ?? "").trim();
    if (changed.has(key)) options[f.name] = value === "" ? null : typed(f, value);
  }
  if (Object.keys(options).length > 0) patch.options = options as unknown as typeof patch.options;
  return patch;
}

/** Another person's change under one's own: their values where one changed nothing, and the names of both sorts. */
export function mergeValues(before: Values, fresh: Values, mine: Values) {
  const theirs = changedKeys(before, fresh);
  const own = new Set(changedKeys(before, mine));
  const differs = (k: string) => (fresh[k] ?? "").trim() !== (mine[k] ?? "").trim();
  const both = theirs.filter((k) => own.has(k) && differs(k));
  const taken = theirs.filter((k) => !own.has(k));
  const values = { ...mine };
  for (const k of taken) values[k] = fresh[k] ?? "";
  return { values, both, taken };
}

/** The fields a refused save names, under the form's keys. What names no field on the form stays in the message. */
export function serverProblems(error: unknown, values: Values): Problems {
  if (!(error instanceof ApiError)) return {};
  if (error.status === 409 && error.code === "conflict") return { name: x.nameTaken() };
  const details: unknown = error.body?.details;
  if (!Array.isArray(details)) return {};
  const problems: Problems = {};
  for (const d of details as { field?: unknown; problem?: unknown }[])
    if (typeof d.field === "string" && typeof d.problem === "string" && d.field in values)
      problems[d.field] ??= d.problem;
  return problems;
}

/** Why a drop was refused, when a catalog still reads through the connection. */
export function inUse(error: unknown): string | undefined {
  if (!(error instanceof ApiError) || error.body?.class !== "KRISHIV_FOREIGN_CATALOG_IN_USE") return undefined;
  const d = (error.body.details ?? {}) as { catalogs?: unknown; others?: unknown };
  const names = Array.isArray(d.catalogs) ? d.catalogs.filter((c) => typeof c === "string").join(", ") : "";
  if (names === "") return m.dropInUseHidden();
  return d.others === true ? m.dropInUseOthers({ names }) : m.dropInUse({ names });
}
