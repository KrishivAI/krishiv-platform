// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The kinds of connection the server offers, stubbed for Playwright: PostgreSQL's manifest as the server answers it.
import type { components } from "../src/lib/api/schema.gen";

type Schemas = components["schemas"];
const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";

const field = (
  name: string,
  type: string,
  rest: Partial<Schemas["ConnectorField"]> = {},
): Schemas["ConnectorField"] => ({
  name,
  type,
  required: false,
  fixed: false,
  moves_secrets: false,
  ...rest,
});

export const POSTGRES_MANIFEST: Schemas["ConnectorManifest"] = {
  kind: "postgres",
  manifest_version: 1,
  fields: [
    field("host", "host", { required: true, moves_secrets: true, max_length: 253 }),
    field("port", "integer", { moves_secrets: true, default: 5432, minimum: 1, maximum: 65_535 }),
    field("database", "text", { required: true, max_length: 255 }),
    field("user", "text", { required: true, max_length: 255 }),
    field("tls", "choice", { moves_secrets: true, default: "verify-full", choices: ["verify-full", "verify-ca"] }),
    field("tls_ca", "certificates", { moves_secrets: true, max_length: 65_536 }),
    field("read.max_sessions", "integer", { default: 4, minimum: 1, maximum: 64 }),
    field("read.statement_timeout_seconds", "integer", { default: 300, minimum: 1, maximum: 86_400 }),
    field("read.read_only", "boolean", { fixed: true, default: true }),
    field("read.replica_host", "host", { moves_secrets: true, max_length: 253 }),
    field("read.max_estimated_rows", "integer", { default: 10_000_000, minimum: 1 }),
    field("read.parallel_min_rows", "integer", { default: 1_000_000, minimum: 1 }),
    field("read.parallel_on_primary", "boolean", { default: false }),
    field("read.large_scan_hint", "choice", { default: "managers", choices: ["managers", "everyone"] }),
  ],
  secrets: [
    { name: "password", required: true },
    { name: "replication_password", required: false },
  ],
  modes: ["full", "append", "merge", "cdc"],
  checks: [],
};

/** A catalog that speaks the Iceberg REST protocol, as the server answers it. Its kind is offered by a test that asks. */
export const ICEBERG_MANIFEST: Schemas["ConnectorManifest"] = {
  kind: "iceberg_rest",
  manifest_version: 1,
  fields: [
    field("uri", "url", { required: true, moves_secrets: true, max_length: 2048 }),
    field("warehouse", "text", { max_length: 1024 }),
    field("auth", "choice", {
      moves_secrets: true,
      default: "bearer",
      choices: ["bearer", "oauth2_client_credentials"],
    }),
    field("client_id", "text", { max_length: 1024 }),
    field("scope", "text", { max_length: 1024 }),
    field("token_uri", "url", { moves_secrets: true, max_length: 2048 }),
    field("tls_ca", "certificates", { moves_secrets: true, max_length: 65_536 }),
  ],
  secrets: [{ name: "credential", required: true }],
  modes: [],
  checks: [],
};

/** What the connectors' routes answer, or nothing for another call. */
export function connectorAnswer(method: string, path: string): object | undefined {
  if (method !== "GET") return undefined;
  if (path === `${W}/connectors`) {
    const { kind, manifest_version, modes } = POSTGRES_MANIFEST;
    return { items: [{ kind, manifest_version, modes }] };
  }
  return path === `${W}/connectors/postgres/manifest` ? POSTGRES_MANIFEST : undefined;
}
