// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The picture of the page of a shared result: see `page-pictures.ts`.
import { COLUMNS, ONE, ROWS, share } from "./result-share-stubs";
import { NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  {
    name: "result-share",
    path: "/w/acme/files/results/rsh_1",
    ready: "Late devices in November",
    at: NOW,
    overrides: {
      [`GET ${ONE}`]: { json: share("ready") },
      [`GET ${ONE}/rows`]: { json: { columns: COLUMNS, rows: ROWS } },
    },
  },
]);
