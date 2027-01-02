// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The replication slots a pipeline has on its sources: which changes of a deploy a person confirmed, and what a pause or
// a deletion puts at stake. The server refuses each of them until the slot is confirmed.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/pipelines-slots.ts";

export type PlannedSlot = components["schemas"]["PlannedSlot"];
type Confirmation = components["schemas"]["SlotConfirmation"];

/** One change of a plan with all that is shown of it: what was ticked is this and nothing that differs in any part. */
export const slotKey = (s: PlannedSlot): string => JSON.stringify(s);

/** What a change does with the publication; nothing where a slot is dropped and its publication is not Krishiv's. */
export function publicationText({ action, publication, publication_mode: mode }: PlannedSlot): string | undefined {
  if (action === "drop") return mode === "managed" ? m.managedDrop({ publication }) : undefined;
  return mode === "managed" ? m.managed({ publication }) : m.provided({ publication });
}

/** The confirmations of the changes in `slots` that were ticked. */
export const confirmations = (
  slots: readonly PlannedSlot[],
  ticked: Readonly<Record<string, boolean>>,
): Confirmation[] =>
  slots
    .filter((s) => ticked[slotKey(s)] === true)
    .map(({ action, connection_id, slot_name, publication, server, database }) => ({
      action,
      connection_id,
      slot_name,
      publication,
      server,
      database,
    }));

export interface SlotAtStake {
  name: string;
  /** The log it holds back now, in bytes. */
  held: number | undefined;
  /** When its log reaches the limit at the present pace. */
  lossAt: string | undefined;
}

export const CONFIRMATION_REQUIRED = "KRISHIV_CDC_CONFIRMATION_REQUIRED";

/** The slots that a refused pause or deletion wants confirmed; none when it was refused for another reason. */
export function slotsAtStake(error: unknown): SlotAtStake[] {
  if (!(error instanceof ApiError) || error.errorClass !== CONFIRMATION_REQUIRED) return [];
  const details: unknown = error.body?.details;
  if (typeof details !== "object" || details === null || !("slots" in details) || !Array.isArray(details.slots))
    return [];
  return details.slots.flatMap((entry: unknown): SlotAtStake[] => {
    if (typeof entry !== "object" || entry === null) return [];
    const { slot_name: name, retained_wal_bytes: held, loss_expected_at: lossAt } = entry as Record<string, unknown>;
    if (typeof name !== "string" || name === "") return [];
    return [
      {
        name,
        held: typeof held === "number" ? held : undefined,
        lossAt: typeof lossAt === "string" ? lossAt : undefined,
      },
    ];
  });
}
