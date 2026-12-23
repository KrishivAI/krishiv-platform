// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A refused open that may be asked for: the server names the item, and who owns it, in the refusal's
// `details.access_request`, and only to a person who can see the item by name, on an item that takes requests. Only a
// 403 has it: a 404 says the same for a hidden item as for one that does not exist. Without it, or with anything else in
// its place, the page keeps its own words. So it does until the request routes are served: a form whose answer can only
// be an error is worse than the refusal.
import { ApiError } from "#lib/api/client.ts";
import { ACCESS_REQUESTS_SERVED } from "./served.ts";

export type Offer = { object: string; name: string; owner: string };

/** The kinds that have a level to ask for. Written out, because the levels table would load with every page that can be
 *  refused; a unit test holds the two together. */
export const REQUESTABLE: readonly string[] = (
  "table streaming_table view metric_view materialized_view volume tag job pipeline dashboard file notebook " +
  "saved_query alert app deployment"
).split(" ");

const record = (v: unknown): Record<string, unknown> | undefined =>
  typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : undefined;
const text = (v: unknown): string | undefined => (typeof v === "string" && v !== "" ? v : undefined);

/** The offer a page may show: none while the server does not answer the request routes. */
export const offerOf = (error: unknown): Offer | undefined => (ACCESS_REQUESTS_SERVED ? readOffer(error) : undefined);

/** The offer in a refusal, whether or not it may be shown yet. */
export function readOffer(error: unknown): Offer | undefined {
  if (!(error instanceof ApiError) || error.status !== 403) return undefined;
  const at = record(record(error.body?.details)?.access_request);
  const object = text(at?.object);
  const name = text(at?.name);
  const by = record(at?.owner);
  const owner = text(by?.name) ?? text(by?.id);
  if (!object || !name || !owner) return undefined;
  // `kind/id`: both parts, or there is nothing to ask for.
  const slash = object.indexOf("/");
  if (slash < 0 || slash === object.length - 1 || !REQUESTABLE.includes(object.slice(0, slash))) return undefined;
  return { object, name, owner };
}
