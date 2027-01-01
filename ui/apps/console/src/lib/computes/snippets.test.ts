// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { clients, needsRoots, ROOTS_FILE, ROOTS_PATH, snippet } from "./snippets";

const E = {
  spark_connect: "c3x.w7k.local.krishiv.test",
  flight_sql: "c3x-f.w7k.local.krishiv.test",
  port: 443,
  tls_root: "public" as const,
};

describe("Connect snippets", () => {
  it("offers MCP only with the workspace's MCP address", () => {
    expect(clients(undefined)).toEqual([]);
    expect(clients(E)).toEqual(["pyspark", "jdbc", "flight_sql"]);
    expect(clients({ ...E, mcp: "https://mcp.acme.test/w/acme" })).toEqual(["pyspark", "jdbc", "flight_sql", "mcp"]);
  });
  it("offers only the clients whose protocol has an address (router off, not published)", () => {
    const off = { spark_connect: "127.0.0.1:15002", flight_sql: null, port: null, tls_root: "platform" as const };
    expect(clients(off)).toEqual(["pyspark"]);
    expect(clients({ ...off, spark_connect: null, flight_sql: "127.0.0.1:32010" })).toEqual(["jdbc", "flight_sql"]);
    expect(clients({ ...off, spark_connect: null })).toEqual([]);
  });
  it("names the Spark Connect name in PySpark and the Flight SQL name in JDBC and ADBC", () => {
    expect(snippet("pyspark", E)).toContain('"sc://c3x.w7k.local.krishiv.test:443/;use_ssl=true;token="');
    expect(snippet("jdbc", E)).toContain(
      "jdbc:arrow-flight-sql://c3x-f.w7k.local.krishiv.test:443/?useEncryption=true",
    );
    expect(snippet("flight_sql", E)).toContain('"grpc+tls://c3x-f.w7k.local.krishiv.test:443"');
    expect(JSON.parse(snippet("mcp", { ...E, mcp: "https://mcp.acme.test/w/acme" }))).toEqual({
      mcpServers: { krishiv: { url: "https://mcp.acme.test/w/acme" } },
    });
  });
  it("takes a member's own host:port as sent when the router is off (port null)", () => {
    const off = {
      spark_connect: "10.0.0.7:15002",
      flight_sql: "10.0.0.7:32010",
      port: null,
      tls_root: "admin" as const,
    };
    expect(snippet("pyspark", off)).toContain('"sc://10.0.0.7:15002/;use_ssl=true;token="');
    expect(snippet("jdbc", off)).toContain("jdbc:arrow-flight-sql://10.0.0.7:32010/?useEncryption=true");
    expect(snippet("flight_sql", off)).toContain('"grpc+tls://10.0.0.7:32010"');
  });
  it("never carries a secret: the token comes from the environment", () => {
    for (const k of ["pyspark", "jdbc", "flight_sql"] as const) {
      const s = snippet(k, E);
      expect(s).not.toMatch(/password/i);
      expect(s).toMatch(/KRISHIV_TOKEN/);
    }
  });
  it("is code only: what a person must know first stands on the page, not in a comment", () => {
    for (const e of [E, { ...E, tls_root: "platform" as const }, { ...E, tls_root: "admin" as const }])
      for (const k of ["pyspark", "jdbc", "flight_sql"] as const) expect(snippet(k, e)).not.toMatch(/^\s*(#|\/\/)/m);
  });
  it("quotes a name for Python", () => {
    expect(snippet("pyspark", { ...E, spark_connect: 'a"b' })).toContain('"sc://a\\"b:443/;use_ssl=true;token="');
  });
  it("trusts the install's roots for the one connection when tls_root is platform", () => {
    const p = { ...E, tls_root: "platform" as const };
    expect(needsRoots(p)).toBe(true);
    expect(needsRoots(E)).toBe(false);
    expect(needsRoots({ tls_root: "admin" })).toBe(false);
    expect(needsRoots(null)).toBe(false);
    const ps = snippet("pyspark", p);
    expect(ps).toContain(`ROOTS = open("${ROOTS_FILE}", "rb").read()`);
    expect(ps).toContain("grpc.ssl_channel_credentials(root_certificates=ROOTS)");
    expect(ps).toContain("SparkSession.builder.channelBuilder(");
    expect(ps).toMatch(/KrishivChannel\(\s*"sc:\/\/c3x\.w7k\.local\.krishiv\.test:443\/;use_ssl=true;token="/);
    expect(snippet("jdbc", p)).toContain(
      `jdbc:arrow-flight-sql://c3x-f.w7k.local.krishiv.test:443/?useEncryption=true&tlsRootCerts=${ROOTS_PATH}`,
    );
    expect(snippet("flight_sql", p)).toContain(
      `"adbc.flight.sql.client_option.tls_root_certs": open("${ROOTS_FILE}").read(),`,
    );
    for (const k of ["pyspark", "jdbc", "flight_sql"] as const) {
      const s = snippet(k, p);
      // Never process-wide roots, never verification off.
      expect(s).not.toMatch(
        /GRPC_DEFAULT_SSL_ROOTS_FILE_PATH|disableCertificateVerification|useEncryption=false|skip_verify/,
      );
    }
  });
  it("uses the client's default roots for public and admin chains", () => {
    for (const tls_root of ["public", "admin"] as const) {
      const e = { ...E, tls_root };
      for (const k of ["pyspark", "jdbc", "flight_sql"] as const) expect(snippet(k, e)).not.toContain(ROOTS_FILE);
    }
  });
});
