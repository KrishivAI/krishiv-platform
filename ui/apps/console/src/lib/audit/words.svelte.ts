// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words for the records: their sentences and the open record. They load beside the first page of records, so
// neither waits for the other, and a load that fails is the read's own failure, with its "Try again".
import { loadPart } from "#lib/nav.ts";

const load = async () => {
  const [sentences, details] = await Promise.all([import("./sentence.ts"), import("./Details.svelte")]);
  return { ...sentences, Details: details.default };
};
export type Words = Awaited<ReturnType<typeof load>>;

let loaded = $state.raw<Words>();

/** None until the first read has ended. */
export const words = (): Words | undefined => loaded;

export async function withWords<T>(read: Promise<T>): Promise<T> {
  const [answer, all] = await Promise.all([read, loaded ?? loadPart(load)]);
  loaded = all;
  return answer;
}
