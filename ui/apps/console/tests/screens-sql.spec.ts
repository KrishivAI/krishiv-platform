// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the SQL editor: see `page-pictures.ts`.
import { pagePictures } from "./page-pictures";
import { MAY_CREATE_JOB } from "./stubs";

pagePictures([{ name: "sql", path: "/w/acme/sql", ready: "New query", overrides: MAY_CREATE_JOB }]);
