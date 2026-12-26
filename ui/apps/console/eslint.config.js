// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import js from "@eslint/js";
import svelte from "eslint-plugin-svelte";
import globals from "globals";
import ts from "typescript-eslint";

const NETWORK = [
  { name: "fetch", message: "Call the API through #lib/api/client.ts (TA5.6)." },
  { name: "XMLHttpRequest", message: "Call the API through #lib/api/client.ts (TA5.6)." },
  { name: "EventSource", message: "Live updates go through the one stream module (TA5.10)." },
  { name: "WebSocket", message: "Data-plane sockets go through their one module (TA5.13)." },
];
const STORAGE = "No secret in storage; layout state only, through #lib/prefs (TA5.12 rule 4).";

export default ts.config(
  {
    ignores: [
      "build/",
      "build-git/",
      "build-parts/",
      ".svelte-kit/",
      ".svelte-kit-parts/",
      "src/lib/api/schema.gen.ts",
      "src/lib/i18n/gen/",
      "test-results/",
      "playwright-report/",
    ],
  },
  js.configs.recommended,
  ...ts.configs.recommended,
  ...svelte.configs.recommended,
  { languageOptions: { globals: { ...globals.browser, ...globals.node } } },
  {
    files: ["**/*.svelte", "**/*.svelte.ts"],
    languageOptions: { parserOptions: { parser: ts.parser, extraFileExtensions: [".svelte"] } },
  },
  {
    files: ["src/**"],
    rules: {
      "no-restricted-properties": [
        "error",
        ...["window", "globalThis", "self"].flatMap((object) =>
          NETWORK.map((n) => ({ object, property: n.name, message: n.message })),
        ),
        { object: "navigator", property: "sendBeacon", message: NETWORK[0].message },
        ...["window", "globalThis", "self"].flatMap((object) =>
          ["localStorage", "sessionStorage"].map((property) => ({ object, property, message: STORAGE })),
        ),
      ],
      "no-restricted-globals": [
        "error",
        ...NETWORK,
        { name: "localStorage", message: STORAGE },
        { name: "sessionStorage", message: STORAGE },
      ],
      // TA5.6 / TA4a.3: a switch over an open value has a default branch that shows the text.
      "default-case": "error",
      "svelte/no-at-html-tags": "error",
      // Security CI for 0.1: no string-to-code paths; {@html} is refused everywhere (no allow-list).
      "no-eval": "error",
      "no-implied-eval": "error",
      "no-new-func": "error",
      "no-script-url": "error",
      "svelte/no-inline-styles": "error",
    },
  },
  {
    // The one module allowed to touch browser storage (layout state only).
    files: ["src/lib/prefs.ts"],
    rules: { "no-restricted-globals": "off" },
  },
  {
    // The only modules allowed to call fetch: the API client, the data plane's calls, an upload's PUT to the store,
    // and the event stream.
    files: ["src/lib/api/client.ts", "src/lib/api/data-plane.ts", "src/lib/api/part.ts", "src/lib/api/stream.ts"],
    rules: { "no-restricted-globals": "off", "no-restricted-properties": "off" },
  },
);
