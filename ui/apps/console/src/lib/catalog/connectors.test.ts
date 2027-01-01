// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  createBody,
  formProblems,
  inUse,
  initialValues,
  mergeValues,
  patchBody,
  savedValues,
  serverProblems,
} from "./connection-values.ts";
import { addressOf, canManage, fieldLabel, kindName, type Manifest, type ManifestField } from "./connectors.ts";
import type { Connection } from "./external.ts";

const field = (name: string, type: string, rest: Partial<ManifestField> = {}) =>
  ({ name, type, required: false, fixed: false, moves_secrets: false, ...rest }) as ManifestField;

const POSTGRES = {
  kind: "postgres",
  manifest_version: 1,
  fields: [
    field("host", "host", { required: true, max_length: 253 }),
    field("port", "integer", { default: 5432, minimum: 1, maximum: 65535 }),
    field("database", "text", { required: true, max_length: 255 }),
    field("user", "text", { required: true, max_length: 255 }),
    field("tls", "choice", { default: "verify-full", choices: ["verify-full", "verify-ca"] }),
    field("tls_ca", "certificates", { max_length: 65_536 }),
    field("read.max_sessions", "integer", { default: 4, minimum: 1, maximum: 64 }),
    field("read.read_only", "boolean", { default: true, fixed: true }),
    field("read.replica_host", "host"),
    field("read.parallel_on_primary", "boolean", { default: false }),
  ],
  secrets: [
    { name: "password", required: true },
    { name: "replication_password", required: false },
  ],
  modes: ["full"],
  checks: ["reach"],
} as unknown as Manifest;

const KAFKA = {
  ...POSTGRES,
  kind: "kafka",
  fields: [field("bootstrap_servers", "servers", { required: true })],
} as unknown as Manifest;

const LAKE = {
  ...POSTGRES,
  kind: "iceberg_rest",
  fields: [
    field("uri", "url", { required: true }),
    field("auth", "choice", { default: "bearer", choices: ["bearer", "oauth2_client_credentials"] }),
    field("client_id", "text"),
    field("scope", "text"),
    field("token_uri", "url"),
  ],
  secrets: [{ name: "credential", required: true }],
} as unknown as Manifest;

const GOOD = {
  ...initialValues(POSTGRES),
  name: " crm_pg ",
  "options.host": "db.example.com",
  "options.database": "app",
  "options.user": "reader",
  "secret_refs.password": "main.app.crm_pw",
};
const problems = (change: Record<string, string>) => Object.keys(formProblems(POSTGRES, { ...GOOD, ...change }));

const refused = (status: number, code: string, rest: object = {}) =>
  new ApiError(status, { code, message: code, support_id: "s", ...rest } as never);

describe("a new connection", () => {
  it("starts from the connector's defaults, without the fields that have one value", () => {
    expect(initialValues(POSTGRES)).toMatchObject({ name: "", "options.port": "5432", "options.tls": "verify-full" });
    expect(initialValues(POSTGRES)).not.toHaveProperty(["options.read.read_only"]);
  });

  it("sends what is required and what differs from a default, the password as a secret's name", () => {
    expect(formProblems(POSTGRES, GOOD)).toEqual({});
    expect(createBody(POSTGRES, GOOD)).toEqual({
      name: "crm_pg",
      kind: "postgres",
      options: { host: "db.example.com", database: "app", user: "reader" },
      secret_refs: { password: "main.app.crm_pw" },
    });
    const more = { "options.port": "6432", "options.read.parallel_on_primary": "true" };
    expect(createBody(POSTGRES, { ...GOOD, ...more }).options).toMatchObject({
      port: 6432,
      "read.parallel_on_primary": true,
    });
  });

  it("names each field that is missing, in the form's order", () => {
    expect(Object.keys(formProblems(POSTGRES, { ...initialValues(POSTGRES), "options.host": " " }))).toEqual([
      "name",
      "options.host",
      "options.database",
      "options.user",
      "secret_refs.password",
    ]);
  });

  it.each(["postgres://u:pw@db.example.com/app", "u@db.example.com", "db.example.com:5432", "db example", "db?x=1"])(
    "refuses %s as a host: it may hold a password, or a port of its own",
    (host) => {
      expect(problems({ "options.host": host })).toEqual(["options.host"]);
      expect(problems({ "options.read.replica_host": host })).toEqual(["options.read.replica_host"]);
    },
  );

  it.each(["10.0.0.4", "::1", "2001:db8::4"])("takes %s as a host", (host) =>
    expect(problems({ "options.host": host })).toEqual([]),
  );

  it.each(["0", "65536", "54x", "-1", "5432.5"])("refuses port %s", (port) =>
    expect(problems({ "options.port": port })).toEqual(["options.port"]),
  );

  const PEM = "-----BEGIN CERTIFICATE-----\nMIIB+/8=\n-----END CERTIFICATE-----\n";
  it("takes certificates and nothing beside them", () => {
    expect(problems({ "options.tls_ca": PEM })).toEqual([]);
    expect(problems({ "options.tls_ca": PEM + PEM })).toEqual([]);
    const key = PEM.replaceAll("CERTIFICATE", "PRIVATE KEY");
    for (const other of ["/etc/ca.pem", key, PEM + key, key + PEM, `${PEM}x`])
      expect(problems({ "options.tls_ca": other })).toEqual(["options.tls_ca"]);
  });

  it("asks for the authority when the host's name is not checked", () => {
    expect(problems({ "options.tls": "verify-ca" })).toEqual(["options.tls_ca"]);
    expect(problems({ "options.tls": "verify-ca", "options.tls_ca": PEM })).toEqual([]);
  });

  it("counts characters, not their halves", () => {
    expect(problems({ "options.user": "é".repeat(255) })).toEqual([]);
    expect(problems({ "options.user": "e".repeat(256) })).toEqual(["options.user"]);
  });

  it.each([
    ["b1.example.com:9092", true],
    ["b1:9092, b2:9092", true],
    ["[2001:db8::4]:9092", true],
    ["b1.example.com", false],
    ["2001:db8::4", false],
    ["b1:9092,", false],
    ["sasl://b1:9092", false],
    ["b1:70000", false],
    [Array.from({ length: 17 }, (_, i) => `b${i}:9092`).join(","), false],
  ])("brokers %s: %s", (servers, ok) =>
    expect("options.bootstrap_servers" in formProblems(KAFKA, { "options.bootstrap_servers": servers })).toBe(!ok),
  );
});

describe("a connection to an Iceberg REST catalog", () => {
  const token = {
    ...initialValues(LAKE),
    name: "lake",
    "options.uri": "https://lake.example.com/catalog",
    "secret_refs.credential": "main.app.token",
  };
  const client = { ...token, "options.auth": "oauth2_client_credentials", "options.client_id": "reader" };

  it.each([
    ["https://lake.example.com", true],
    ["https://lake.example.com:8443/a/b", true],
    ["https://[2001:db8::4]/a", true],
    ["http://lake.example.com", false],
    ["lake.example.com", false],
    ["https://u:pw@lake.example.com", false],
    ["https://lake.example.com/a?token=x", false],
    ["https://lake.example.com/a#b", false],
    ["https://", false],
  ])("address %s: %s", (uri, ok) =>
    expect("options.uri" in formProblems(LAKE, { ...token, "options.uri": uri })).toBe(!ok),
  );

  it("needs a client only for a client's sign-in", () => {
    expect(formProblems(LAKE, token)).toEqual({});
    expect(formProblems(LAKE, client)).toEqual({});
    expect(Object.keys(formProblems(LAKE, { ...client, "options.client_id": " " }))).toEqual(["options.client_id"]);
  });

  it("sends nothing of a client with a token, and takes it away from a saved one", () => {
    const back = { ...client, "options.scope": "all", "options.token_uri": "no address", "options.auth": "bearer" };
    expect(formProblems(LAKE, back)).toEqual({});
    expect(createBody(LAKE, back).options).toEqual({ uri: "https://lake.example.com/catalog" });
    expect(patchBody(LAKE, client, { ...client, "options.auth": "bearer" })).toEqual({
      options: { auth: "bearer", client_id: null },
    });
  });

  it("points at its address", () => {
    expect(addressOf({ options: { uri: "https://lake.example.com" } } as unknown as Connection)).toBe(
      "https://lake.example.com",
    );
  });
});

describe("a change", () => {
  const saved = {
    id: "con_1",
    name: "crm_pg",
    kind: "postgres",
    options: { host: "db.example.com", port: 5432, database: "app", user: "reader", "read.replica_host": "r1" },
    secret_refs: { password: null },
    version: 3,
  } as unknown as Connection;
  const before = savedValues(POSTGRES, saved);

  it("sends only the changed fields; an emptied one goes back to its default", () => {
    expect(patchBody(POSTGRES, before, before)).toEqual({});
    const after = { ...before, name: "crm", "options.port": "6432", "options.read.replica_host": "" };
    expect(patchBody(POSTGRES, before, after)).toEqual({
      name: "crm",
      options: { port: 6432, "read.replica_host": null },
    });
  });

  it("asks for no secret: they are replaced one at a time", () => {
    expect(before).not.toHaveProperty(["secret_refs.password"]);
    expect(formProblems(POSTGRES, before)).toEqual({});
  });

  it("keeps one's own values over another person's, and takes theirs elsewhere", () => {
    const fresh = { ...before, "options.port": "7000", "options.user": "etl", name: "same" };
    const mine = { ...before, "options.port": "6432", name: "same" };
    const merged = mergeValues(before, fresh, mine);
    expect(merged.values).toMatchObject({ "options.port": "6432", "options.user": "etl", name: "same" });
    expect(merged.both).toEqual(["options.port"]);
    expect(merged.taken).toEqual(["options.user"]);
  });

  it("knows a caller who may manage it by the secrets it is shown", () => {
    expect(canManage(saved)).toBe(true);
    expect(canManage({ secret_refs: {} })).toBe(false);
  });
});

describe("a refusal", () => {
  it("puts the server's words on the fields the form has", () => {
    const details = [
      { field: "options.host", problem: "Not a host." },
      { field: "options", problem: "Unknown option." },
    ];
    expect(serverProblems(refused(400, "invalid_request", { details }), GOOD)).toEqual({
      "options.host": "Not a host.",
    });
    expect(Object.keys(serverProblems(refused(409, "conflict"), GOOD))).toEqual(["name"]);
    expect(serverProblems(new Error("offline"), GOOD)).toEqual({});
  });

  it("names the catalogs that hold a connection, and says when there are others", () => {
    const held = (details: object) =>
      inUse(refused(409, "conflict", { class: "KRISHIV_FOREIGN_CATALOG_IN_USE", details }));
    expect(held({ catalogs: ["crm", "erp"], others: false })).toContain("crm, erp");
    expect(held({ catalogs: ["crm"], others: true })).toContain("others you cannot see");
    expect(held({ catalogs: [], others: true })).toContain("cannot see");
    expect(inUse(refused(409, "conflict"))).toBeUndefined();
  });
});

it("names what it knows and shows the server's word for the rest", () => {
  expect([kindName("postgres"), kindName("mysql")]).toEqual(["Postgres", "mysql"]);
  expect([fieldLabel("postgres", "host"), fieldLabel("mysql", "charset")]).toEqual(["Host", "charset"]);
  expect(addressOf({ options: { host: "db", port: 5432 } } as never)).toBe("db:5432");
  expect(addressOf({ options: { bootstrap_servers: "b1:9092" } } as never)).toBe("b1:9092");
});
