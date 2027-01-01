// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the name dialog asks for: the person's own name, a passkey's or the organization's.
export type Naming = {
  title: string;
  /** The name as it is now; read again at Save, as a refused save reads it anew. */
  current: () => string;
  autocomplete: "name" | "off";
  /** What is wrong with a name before it is sent, where the rule is another than a person's or a passkey's. */
  problem?: (name: string) => string | undefined;
  save: (name: string) => Promise<void>;
  /** What the field says of a refused save. */
  refused: (error: unknown) => string;
};
