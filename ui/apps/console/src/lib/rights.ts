// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the person may do with a saved object, as the API says it. The page leaves out a control that the server would
// refuse; the server still decides.
import type { components } from "#lib/api/schema.gen.ts";

type Rights = readonly components["schemas"]["ObjectPrivilege"][];
export const may = (object: { privileges: Rights }, right: "WRITE" | "MANAGE"): boolean =>
  object.privileges.includes(right);
