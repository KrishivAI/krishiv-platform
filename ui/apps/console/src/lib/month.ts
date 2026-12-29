// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
/** A `YYYY-MM` month in words, in `locale`. */
export const monthText = (month: string, locale: string) =>
  new Intl.DateTimeFormat(locale, { timeZone: "UTC", month: "long", year: "numeric" }).format(
    new Date(`${month}-01T00:00:00Z`),
  );
