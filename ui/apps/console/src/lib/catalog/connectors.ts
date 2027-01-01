// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the pages of a connection say of it: the names of its kind, fields and choices, and where it points. Its forms
// are in `connection-values.ts`, which a list or a detail page does not load.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/connectors.ts";
import * as x from "#lib/i18n/gen/external.ts";
import type { Connection } from "./external.ts";
import { catalogKeys as keys } from "./keys.ts";

type Schemas = components["schemas"];
export type Connector = Schemas["Connector"];
export type Manifest = Schemas["ConnectorManifest"];
export type ManifestField = Schemas["ConnectorField"];
export type ManifestSecret = Schemas["ConnectorSecret"];
export type Values = Record<string, string>;
export type Problems = Record<string, string>;
export type Option = string | number | boolean | null | undefined;

/** Every kind of connection the server knows; the answer is one page. */
export const connectorsQuery = (ws: string) => ({
  queryKey: keys.connectors(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/connectors", { params: { path: { ws } } })).items,
});

export const manifestQuery = (ws: string, kind: string) => ({
  queryKey: keys.connectorManifest(ws, kind),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/connectors/{kind}/manifest", { params: { path: { ws, kind } } })),
});

const KINDS: Partial<Record<string, () => string>> = {
  postgres: m.kindPostgres,
  kafka: m.kindKafka,
  iceberg_rest: m.kindIceberg,
};
const MODES: Partial<Record<string, () => string>> = {
  full: m.modeFull,
  append: m.modeAppend,
  merge: m.modeMerge,
  cdc: m.modeCdc,
};
/** What the console calls a kind; the server's own word for one that is newer than the console. */
export const kindName = (kind: string): string => KINDS[kind]?.() ?? kind;
export const modeName = (mode: string): string => MODES[mode]?.() ?? mode;

const LABELS: Partial<Record<string, () => string>> = {
  host: x.fieldHost,
  port: x.fieldPort,
  database: x.fieldDatabase,
  user: x.fieldUser,
  "kafka.user": m.fieldKafkaUser,
  tls: m.fieldTls,
  tls_ca: m.fieldTlsCa,
  bootstrap_servers: m.fieldBootstrap,
  sasl_mechanism: m.fieldMechanism,
  uri: m.fieldUri,
  warehouse: m.fieldWarehouse,
  auth: m.fieldMechanism,
  client_id: m.fieldClientId,
  scope: m.fieldScope,
  token_uri: m.fieldTokenUri,
  "read.max_sessions": m.fieldSessions,
  "read.statement_timeout_seconds": m.fieldTimeout,
  "read.replica_host": m.fieldReplica,
  "read.max_estimated_rows": m.fieldEstimated,
  "read.parallel_min_rows": m.fieldParallelRows,
  "read.parallel_on_primary": m.fieldParallelPrimary,
  "read.large_scan_hint": m.fieldHint,
};
/** A field's label; its own name when the connector is newer than the console. */
export const fieldLabel = (kind: string, name: string): string =>
  (LABELS[`${kind}.${name}`] ?? LABELS[name])?.() ?? name;

const CHOICES: Partial<Record<string, () => string>> = {
  "tls.verify-full": m.tlsFull,
  "tls.verify-ca": m.tlsCa,
  "auth.bearer": m.authBearer,
  "auth.oauth2_client_credentials": m.authClient,
  "read.large_scan_hint.managers": m.hintManagers,
  "read.large_scan_hint.everyone": m.hintEveryone,
};
export const choiceLabel = (field: string, choice: string): string => CHOICES[`${field}.${choice}`]?.() ?? choice;

export const text = (value: Option): string => (value === null || value === undefined ? "" : String(value));

/** A connection's options, or none: an option the caller may not see is not in the answer. */
export const optionsOf = (connection: Pick<Connection, "options">): Record<string, Option> =>
  connection.options as unknown as Record<string, Option>;

/** The kinds that become a catalog. Every other one ends on its connection's page. */
export const registers = (kind: string): boolean => kind === "postgres" || isCatalog(kind);
/** Whether a kind holds tables in namespaces, with no database to choose. */
export const isCatalog = (kind: string): boolean => kind === "iceberg_rest";

/** Where a connection points, in one line. */
export function addressOf(connection: Pick<Connection, "options">): string {
  const o = optionsOf(connection);
  const host = text(o.host ?? o.bootstrap_servers ?? o.uri);
  return o.port && host !== "" ? `${host}:${text(o.port)}` : host;
}

/** The server shows a connection's secrets only to those who may manage it. This holds while every kind has a required
    secret: with none set, a manager would look like anyone else. */
export const canManage = (connection: Pick<Connection, "secret_refs">): boolean =>
  Object.keys(connection.secret_refs).length > 0;
