// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import * as em from "#lib/i18n/gen/jobs-edit.ts";
import type { IconName } from "#lib/ui/icons.ts";
import type { TaskKind } from "./form.ts";

export const KIND_LABEL: Record<TaskKind, () => string> = {
  sql: em.kindSql,
  python: em.kindPython,
  condition: em.kindCondition,
  run_job: em.kindRunJob,
  for_each: em.kindForEach,
  ingest: em.kindIngest,
  container: em.kindContainer,
};
export const KIND_ICON: Record<TaskKind, IconName> = {
  sql: "code",
  python: "file",
  condition: "sliders",
  run_job: "jobs",
  for_each: "layers",
  ingest: "db",
  container: "cpu",
};
