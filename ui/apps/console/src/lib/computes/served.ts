// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The parts of a compute's page whose routes the server does not answer yet. A closed part is not shown and nothing
// asks for it. RT2-j adds the routes and opens each part here; `src/lib/api/served.test.ts` fails when a part opens
// before its route is served, or stays closed after.

export type ServedPart = "sessions" | "workload" | "events" | "roots";

export const SERVED: Readonly<Record<ServedPart, boolean>> = {
  sessions: false, // GET …/sessions and …/capabilities, POST …/sessions/{session}:close
  workload: false, // GET …/workload and …/capabilities
  events: false, // GET …/events
  roots: false, // GET /w/{ws}/trust-roots.pem
};
