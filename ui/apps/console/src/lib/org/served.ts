// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server answers the backup routes (`GET|PUT /api/v1/org/system/backup-schedule`,
// `GET|POST /api/v1/org/system/backups`) and the host has the `restore` command the page shows. While false, System
// health does not lead to the Backups page and its address is not found. Set this to `true` only when both are there;
// `src/lib/api/served.test.ts` checks the routes, the command has to be tried on a host with the syntax shown.
export const BACKUPS_SERVED: boolean = false;
