// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Replay from a task (`POST …/runs/{run}:replay`) is not answered by the server yet, so a finished run does not offer
// it. `src/lib/api/served.test.ts` fails when this opens before the route is served, or stays closed after.
export const REPLAY_SERVED: boolean = false;

// Backfill (`POST …/jobs/{job}:backfill`, its list and its cancel) is not answered yet either: the job page shows
// neither the button nor the progress. The progress also needs the `backfill` filter on `GET …/runs`. The same test
// watches both.
export const BACKFILL_SERVED: boolean = false;
