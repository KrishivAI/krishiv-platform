// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The Connect panel's snippets (CO4): PySpark over Spark Connect, JDBC and Python ADBC over Flight SQL (its name
// carries `-f`), and the platform MCP when the workspace has one. No password is ever in a snippet: the token comes
// from `krishiv login` or a token of the person's own (/me/tokens), read from the environment. With the router on a
// name is a host on `port` 443 (TLS); with it off (one machine) it is already the member's `host:port` and `port` is
// null, and a protocol with no client-reachable address is null (`endpoints_note` says why, shown beside the panel).
// Ports always serve TLS ("TLS in both forms"): with `tls_root` `platform` the snippets trust the install's roots
// (`ROOTS_FILE`, downloaded from the panel) for the one connection only, never a process-wide store and never a
// switch that turns verification off: PySpark through a channel builder's `root_certificates` (pyspark 4.0/4.1
// `DefaultChannelBuilder.toChannel`), JDBC's `tlsRootCerts` (a PEM path; Arrow Flight SQL JDBC driver), ADBC's
// `adbc.flight.sql.client_option.tls_root_certs` (the PEM's contents). `public` and `admin` use the client's default
// roots.
import type { Compute } from "./model";

export type Client = "pyspark" | "jdbc" | "flight_sql" | "mcp";

/** The name the panel's download gives the install's roots, and the snippets read. */
export const ROOTS_FILE = "krishiv-roots.pem";
/** Where JDBC reads the saved bundle: an absolute placeholder, since a relative path resolves against the JVM's
 * working directory. */
export const ROOTS_PATH = `/path/to/${ROOTS_FILE}`;

type Endpoints = NonNullable<Compute["endpoints"]>;

/** Whether the client needs the install's roots to verify this compute's chain. */
export function needsRoots(endpoints: Pick<Endpoints, "tls_root"> | null | undefined): boolean {
  return endpoints?.tls_root === "platform";
}

/** The clients this compute can show, in the panel's order: each only with its protocol's address (MCP with the
 * workspace's MCP address). */
export function clients(endpoints: Compute["endpoints"] | undefined): Client[] {
  if (!endpoints) return [];
  const out: Client[] = [];
  if (endpoints.spark_connect) out.push("pyspark");
  if (endpoints.flight_sql) out.push("jdbc", "flight_sql");
  if (endpoints.mcp) out.push("mcp");
  return out;
}

/** The text to paste for one client (one `clients` offered); the names are the server's, quoted for the language
 * they sit in. */
export function snippet(client: Client, endpoints: Endpoints): string {
  const roots = needsRoots(endpoints);
  switch (client) {
    case "pyspark": {
      const url = `${py(`sc://${at(endpoints.spark_connect, endpoints)}/;use_ssl=true;token=`)} + os.environ["KRISHIV_TOKEN"]`;
      if (roots)
        return [
          "import os",
          "import grpc",
          "from pyspark.sql.connect.client import DefaultChannelBuilder",
          "from pyspark.sql.connect.session import SparkSession",
          "",
          `# ${ROOTS_FILE}: the install's roots, trusted for this connection only`,
          `ROOTS = open(${py(ROOTS_FILE)}, "rb").read()`,
          "",
          "",
          "class KrishivChannel(DefaultChannelBuilder):",
          "    def toChannel(self):",
          "        creds = grpc.composite_channel_credentials(",
          "            grpc.ssl_channel_credentials(root_certificates=ROOTS),",
          "            grpc.access_token_call_credentials(self.token),",
          "        )",
          "        return self._secure_channel(self.endpoint, creds)",
          "",
          "",
          "# KRISHIV_TOKEN: krishiv login, or Profile, Tokens",
          "spark = SparkSession.builder.channelBuilder(",
          `    KrishivChannel(${url})`,
          ").getOrCreate()",
        ].join("\n");
      return [
        "import os",
        "from pyspark.sql import SparkSession",
        "",
        "# KRISHIV_TOKEN: krishiv login, or Profile, Tokens",
        "spark = SparkSession.builder.remote(",
        `    ${url}`,
        ").getOrCreate()",
      ].join("\n");
    }
    case "jdbc":
      return [
        "# Arrow Flight SQL JDBC driver; the token is a connection property, never in the URL you share",
        `jdbc:arrow-flight-sql://${at(endpoints.flight_sql, endpoints)}/?useEncryption=true${roots ? `&tlsRootCerts=${ROOTS_PATH}` : ""}`,
        "token=<KRISHIV_TOKEN>",
      ].join("\n");
    case "flight_sql":
      return [
        "import os",
        "import adbc_driver_flightsql.dbapi as flight_sql",
        "",
        "conn = flight_sql.connect(",
        `    ${py(`grpc+tls://${at(endpoints.flight_sql, endpoints)}`)},`,
        "    db_kwargs={",
        '        "adbc.flight.sql.authorization_header": "Bearer " + os.environ["KRISHIV_TOKEN"],',
        ...(roots
          ? [
              `        # ${ROOTS_FILE}: the install's roots (their contents), trusted for this connection only`,
              `        "adbc.flight.sql.client_option.tls_root_certs": open(${py(ROOTS_FILE)}).read(),`,
            ]
          : []),
        "    },",
        ")",
      ].join("\n");
    default: // "mcp"
      return JSON.stringify({ mcpServers: { krishiv: { url: endpoints.mcp ?? "" } } }, null, 2);
  }
}

/** `host:port` for a name: the router's host with its port, or the member's address as the server sent it. */
function at(name: string | null, endpoints: Pick<Endpoints, "port">): string {
  const n = name ?? "";
  return endpoints.port == null ? n : `${n}:${endpoints.port}`;
}

/** A Python string literal of `s` (JSON's escaping is valid Python for these characters). */
function py(s: string): string {
  return JSON.stringify(s);
}
