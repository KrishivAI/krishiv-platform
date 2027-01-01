// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release has the guided setup. The server answers `GET /api/v1/w/{ws}/onboarding`, `:dismiss` and
// `:restore`; the live page the agent prompt names (`https://krishiv.ai/new`) is not there yet. While false, Home never
// asks for the steps or leaves for the page, Help does not name it, and its address is not found. Set this to `true`
// only when that address opens; `src/lib/api/served.test.ts` checks the routes.
export const ONBOARDING_SERVED: boolean = false;
