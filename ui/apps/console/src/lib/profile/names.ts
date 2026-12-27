// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the name dialog asks for: the person's own name, or a passkey's.
export type Naming = {
  title: string;
  /** The name as it is now; read again at Save, as a refused save reads it anew. */
  current: () => string;
  autocomplete: "name" | "off";
  save: (name: string) => Promise<void>;
  /** What the field says of a refused save. */
  refused: (error: unknown) => string;
};
