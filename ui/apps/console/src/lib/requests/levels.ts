// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The levels a person may ask for, and the length of the message that goes along.
import { kindOf, levelsOf, verbsOf, type Level } from "#lib/share/levels.ts";

const ASKED: readonly Level[] = ["view", "run", "edit"];

/** Managing is given by sharing, never asked for; a kind without reading (a compute, a schema) takes no request. */
export const requestLevels = (object: string): Level[] => levelsOf(kindOf(object)).filter((l) => ASKED.includes(l));

/** The level whose verbs are exactly those asked for. `undefined` when none is, so that no other level stands for them. */
export const askedLevel = (object: string, verbs: readonly string[]): Level | undefined =>
  levelsOf(kindOf(object)).find((l) => {
    const holds = verbsOf(kindOf(object), l);
    return holds.every((v) => verbs.includes(v)) && verbs.every((v) => holds.includes(v));
  });

export const MESSAGE_MAX = 500;
/** Characters as the server counts them: an emoji is one, not the two units of a JavaScript string. */
export const lengthOf = (message: string): number => [...message].length;
