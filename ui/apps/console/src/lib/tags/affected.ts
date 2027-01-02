// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a change of a tag would block, asked before the change is made: a person confirms it once they have seen it.
import { ApiError, api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/tags-affected.ts";
import { type TagAssignment, targetOf } from "./assign.ts";
import { Unasked } from "./model.ts";
import { unassignTag } from "./queries.ts";

export type AffectedViews = components["schemas"]["AffectedViews"];
export type Change = components["schemas"]["AffectedViewsQuestion"];

export const goOn = m.goOn;

/**
 * What `change` would block, where that is anything. A refusal is thrown as it came: the change itself would get the
 * same one. An answer that was lost is an `Unasked`, so that no form says the change may have been made.
 */
export async function affectedBy(ws: string, tag: string, change: Change): Promise<AffectedViews | undefined> {
  let would: AffectedViews;
  try {
    would = body(
      await api.POST("/api/v1/w/{ws}/tags/{tag}/affected-views", { params: { path: { ws, tag } }, body: change }),
    );
  } catch (error) {
    if (error instanceof ApiError && error.status < 500) throw error;
    throw new Unasked(m.unchecked());
  }
  return would.count + would.uncovered_count > 0 ? would : undefined;
}

/** What a person sees before they confirm, and the words of the button that goes on. */
export type Warning = { views: AffectedViews; goOn: string };

/** Takes the tag off `a`. Where that blocks views and the person has not `seen` them, nothing is changed and they are
 *  the answer. */
export async function takeOff(ws: string, tag: string, a: TagAssignment, seen: boolean): Promise<Warning | undefined> {
  const change: Change = { change: "unassign", object: a.object, ...(a.column ? { column: a.column } : {}) };
  const views = seen ? undefined : await affectedBy(ws, tag, change);
  if (views) return { views, goOn: goOn() };
  await unassignTag(ws, tag, targetOf(a), a.column);
  return undefined;
}
