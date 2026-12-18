// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The resources of a deployment in words.
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/deployment.ts";

export type Resource = components["schemas"]["ProjectDeploymentResource"];

export function resourceView(state: string): { word: string; tone: Tone } {
  switch (state) {
    case "pending":
      return { word: m.resourcePending(), tone: "plain" };
    case "done":
      return { word: m.resourceDone(), tone: "ok" };
    case "failed":
      return { word: m.resourceFailed(), tone: "err" };
    case "not_run":
      return { word: m.resourceNotRun(), tone: "warn" };
    default:
      return { word: m.resourceUnknown(), tone: "plain" };
  }
}

/** What the deployment does to the resource; a newer release's action is shown as sent. */
export function actionText(action: string): string {
  return action === "create"
    ? m.actionCreate()
    : action === "update"
      ? m.actionUpdate()
      : action === "delete"
        ? m.actionDelete()
        : action;
}

/** The job a resource made or changed, for a link to its page; none for another kind, or a job that was deleted. */
export function jobOf(r: Pick<Resource, "action" | "object_id" | "state">): string | undefined {
  if (!r.object_id?.startsWith("job_")) return undefined;
  return r.action === "delete" && r.state === "done" ? undefined : r.object_id;
}
