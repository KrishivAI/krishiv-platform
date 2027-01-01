// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of a workspace's audit page: see `page-pictures.ts`.
import { AUDIT_OVERRIDES, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([{ name: "audit", path: "/w/acme/audit", ready: "Audit log", at: NOW, overrides: AUDIT_OVERRIDES }]);
