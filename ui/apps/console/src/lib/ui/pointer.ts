// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
/** Whether the main pointer is a finger: a sentence then names a button to tap, never a key to press. */
export const touch = (): boolean => window.matchMedia("(pointer: coarse)").matches;
