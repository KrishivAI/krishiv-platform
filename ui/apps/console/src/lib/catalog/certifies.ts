// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

/** Whether the person may certify. An answer that did not come is a no: the action is then not offered. */
export const certifiesQuery = (ws: string) => ({
  queryKey: ["w", ws, "certifies"] as const,
  queryFn: async (): Promise<boolean> => {
    // Asked on its own: a page that only shows the object does not wait for this code.
    const { mayCertify } = await import("./may-certify.ts");
    return mayCertify(ws);
  },
  staleTime: 5 * 60_000,
  retry: false,
});
