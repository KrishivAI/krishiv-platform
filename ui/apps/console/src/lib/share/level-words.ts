// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The levels' names, apart from the other words of sharing: Home says one without loading those.
import * as m from "#lib/i18n/gen/levels.ts";
import type { Level } from "./levels.ts";

const NAMES: Record<Level, () => string> = {
  use: m.levelUse,
  view: m.levelView,
  run: m.levelRun,
  edit: m.levelEdit,
  manage: m.levelManage,
};
export const levelWord = (level: Level): string => NAMES[level]();
