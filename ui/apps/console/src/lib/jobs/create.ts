// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Saves the new job of its page. The page loads this once it is open, as nobody saves before that.
import type { QueryClient } from "@tanstack/svelte-query";
import { api, body } from "#lib/api/client.ts";
import { addressOf, usableComputesNow } from "#lib/computes/at-save.ts";
import { newJobCompute } from "#lib/computes/only.ts";
import { definitionOf, type JobFormValues } from "./form.ts";

/**
 * `same`, taken when the draft was begun, throws once somebody else is signed in: the computes are read first, and
 * the job would be made, and run, as that person. `id` is the id of the workspace called `name` when the draft was begun. `at`: its
 * part of the address now.
 */
export async function createJob(
  client: QueryClient,
  name: string,
  id: string,
  v: JobFormValues,
  same: () => Promise<void>,
) {
  const compute = v.compute || newJobCompute(await usableComputesNow(client, name, id));
  await same();
  const job = body(
    await api.POST("/api/v1/w/{ws}/jobs", {
      params: { path: { ws: id } },
      body: { name: v.name.trim(), definition: definitionOf({ ...v, compute }) },
    }),
  );
  return { job, at: await addressOf(name, id) };
}
