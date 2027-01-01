// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of a workspace's audit page: see `page-gates.ts`.
import { AUDIT_OVERRIDES } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([{ path: "/w/acme/audit", ready: "Audit log", controls: 22, overrides: AUDIT_OVERRIDES }]);
