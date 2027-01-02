// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server answers `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/drift` (VC3-S). With
// `false` a target offers no way to the changes outside its project, and their address is not found;
// `src/lib/api/served.test.ts` fails when this and the server's list disagree.
export const DRIFT_SERVED: boolean = true;
