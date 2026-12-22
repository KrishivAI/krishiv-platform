// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A refused open that may be asked for: the server names the item, and who owns it, in the refusal's
// `details.access_request`, and only to a person who can see the item by name, on an item that takes requests. Without
// it, or with anything else in its place, the page keeps its own "not found".
import { ApiError } from "#lib/api/client.ts";
import { requestLevels } from "./levels.ts";

export type Offer = { object: string; name: string; owner: string };

const record = (v: unknown): Record<string, unknown> | undefined =>
  typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : undefined;
const text = (v: unknown): string | undefined => (typeof v === "string" && v !== "" ? v : undefined);

export function offerOf(error: unknown): Offer | undefined {
  if (!(error instanceof ApiError) || (error.status !== 403 && error.status !== 404)) return undefined;
  const at = record(record(error.body?.details)?.access_request);
  const object = text(at?.object);
  const name = text(at?.name);
  const by = record(at?.owner);
  const owner = text(by?.name) ?? text(by?.id);
  if (!object || !name || !owner || requestLevels(object).length === 0) return undefined;
  return { object, name, owner };
}
