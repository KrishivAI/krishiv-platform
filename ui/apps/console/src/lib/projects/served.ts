// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server answers `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/drift` (VC3-S). Until
// then a target offers no way to the changes outside its project, and their address is not found. Set this to `true`
// in the change that mounts the handler; `src/lib/api/served.test.ts` fails when the two disagree.
export const DRIFT_SERVED: boolean = false;
