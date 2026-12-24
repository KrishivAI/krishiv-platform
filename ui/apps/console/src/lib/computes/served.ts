// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The parts of a compute's page that each need a route of their own. A closed part is not shown and nothing asks for
// it. Every route is served now; `src/lib/api/served.test.ts` fails when an open part's route is not.

export type ServedPart = "sessions" | "workload" | "events" | "roots";

export const SERVED: Readonly<Record<ServedPart, boolean>> = {
  sessions: true, // GET …/sessions and …/capabilities, POST …/sessions/{session}:close
  workload: true, // GET …/workload and …/capabilities
  events: true, // GET …/events
  roots: true, // GET /w/{ws}/trust-roots.pem
};
