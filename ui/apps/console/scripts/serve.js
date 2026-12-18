// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A stand-in for platformd's console serving until platformd serves the built files itself: the same production
// policy header and the same serving rules, so the U6 run sees what production sends. Test-only; never shipped.
import { createReadStream, readFileSync, statSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { createServer } from "node:http";
import { extname, join, normalize, resolve, sep } from "node:path";

const root = resolve(process.argv[2] ?? "build");
const port = Number(process.env.PORT ?? 4173);
const { "script-src": hashes } = JSON.parse(readFileSync(join(root, "csp-script-hashes.json"), "utf8"));

// The browser features the console may use (passkeys, copying a secret); every other powerful feature is off.
// The same text as PERMISSIONS_POLICY in crates/krishiv-platform-api/src/console.rs (a unit test there checks).
export const permissionsPolicy =
  "publickey-credentials-get=(self), publickey-credentials-create=(self), clipboard-write=(self), camera=(), microphone=(), geolocation=(), payment=(), usb=(), serial=(), hid=(), bluetooth=(), display-capture=(), screen-wake-lock=(), xr-spatial-tracking=()";

/**
 * The object store's public address (`KRISHIV_OBJECT_STORE_PUBLIC_URL`, as platformd reads it): upload part URLs go
 * there, so its origin joins `connect-src`. Only an `http(s)` URL with no user info, path,
 * query or fragment; anything else stops the server.
 * @param {string | undefined} raw
 * @returns {string[]}
 */
function storeOrigins(raw) {
  if (raw === undefined || raw === "") return [];
  const url = new URL(raw);
  const bare = url.username === "" && url.password === "" && url.search === "" && url.hash === "";
  if (!["http:", "https:"].includes(url.protocol) || !bare || !["", "/"].includes(url.pathname)) {
    throw new Error(`KRISHIV_OBJECT_STORE_PUBLIC_URL is not an origin: ${raw}`);
  }
  return [url.origin];
}
const connect = ["'self'", ...storeOrigins(process.env.KRISHIV_OBJECT_STORE_PUBLIC_URL)];

export const policy = [
  "default-src 'none'",
  `script-src 'self' ${hashes.join(" ")}`,
  "style-src 'self'",
  "img-src 'self' blob:",
  "font-src 'self'",
  `connect-src ${connect.join(" ")}`,
  "manifest-src 'self'",
  // U5 plans the graph layout in a Web Worker from our own origin.
  "worker-src 'self'",
  "frame-src 'none'",
  "frame-ancestors 'none'",
  "base-uri 'none'",
  "form-action 'self'",
  "object-src 'none'",
].join("; ");
// Left for platformd: `report-to` for violations needs its reporting endpoint; this stand-in has none.

/** @type {Record<string, string>} */
const types = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff2": "font/woff2",
  ".txt": "text/plain; charset=utf-8",
};

/** @param {string} path */
function isFile(path) {
  try {
    return statSync(path).isFile();
  } catch {
    return false;
  }
}

/** @param {import("node:http").ServerResponse} res @param {string} file */
function send(res, file) {
  const stream = createReadStream(file);
  stream.on("error", () => {
    if (!res.headersSent) res.writeHead(500);
    res.end();
  });
  stream.pipe(res);
}

/** The TA4.6 error object, with a support id as platformd gives every answer. @param {string} code @param {string} cls @param {string} message */
function errorBody(code, cls, message) {
  return JSON.stringify({ error: { code, class: cls, message, support_id: randomBytes(16).toString("hex") } });
}

createServer((req, res) => {
  const url = new URL(req.url ?? "/", "http://localhost");
  let path;
  try {
    path = decodeURIComponent(url.pathname);
  } catch {
    res.writeHead(400, { "Content-Type": "application/json" });
    res.end(errorBody("KRISHIV_BAD_REQUEST", "invalid_argument", "malformed path"));
    return;
  }
  res.setHeader("Content-Security-Policy", policy);
  res.setHeader("Cross-Origin-Opener-Policy", "same-origin");
  res.setHeader("Cross-Origin-Embedder-Policy", "require-corp");
  res.setHeader("Cross-Origin-Resource-Policy", "same-origin");
  res.setHeader("Permissions-Policy", permissionsPolicy);
  res.setHeader("X-Content-Type-Options", "nosniff");
  res.setHeader("Referrer-Policy", "no-referrer");
  if (path.startsWith("/api/")) {
    // TA5.3: an unknown path under /api/ gets the JSON error of TA4.6, never the fallback page.
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end(errorBody("KRISHIV_NOT_FOUND", "not_found", "no such route"));
    return;
  }
  // A path with a `..` segment, a backslash or NUL never reaches the disk; the joined file must lie under root.
  const unsafe = path.split("/").includes("..") || path.includes("\\") || path.includes("\0");
  const file = normalize(join(root, path));
  if (!unsafe && file.startsWith(root + sep) && isFile(file)) {
    const immutable = path.startsWith("/_app/immutable/");
    res.writeHead(200, {
      "Content-Type": types[extname(file)] ?? "application/octet-stream",
      "Cache-Control": immutable ? "public, max-age=31536000, immutable" : "no-cache",
    });
    send(res, file);
    return;
  }
  if (path.startsWith("/_app/immutable/")) {
    // TA5.3, review finding 12: a missing chunk is 404, never HTML.
    res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
    res.end("not found");
    return;
  }
  res.writeHead(200, { "Content-Type": types[".html"], "Cache-Control": "no-cache" });
  send(res, join(root, "fallback.html"));
}).listen(port, "127.0.0.1", () => console.log(`console on http://127.0.0.1:${port}`));
