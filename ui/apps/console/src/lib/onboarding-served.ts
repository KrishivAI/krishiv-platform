// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release has the guided setup: the server's `GET /api/v1/w/{ws}/onboarding`, `:dismiss` and `:restore`,
// and the live page the agent prompt names (`https://krishiv.ai/new`). While false, Home never asks for the steps or
// leaves for the page, Help does not name it, and its address is not found. Set this to `true` only when both are
// there; `src/lib/api/served.test.ts` checks the routes, the address has to be opened.
export const ONBOARDING_SERVED: boolean = false;
