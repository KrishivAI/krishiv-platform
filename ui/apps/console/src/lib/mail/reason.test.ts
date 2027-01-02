// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { mayArrive, reasonOf } from "./reason.ts";

it("has words of its own for each reason, and the general ones for a reason it does not know", () => {
  const known = [
    "unresolved",
    "address_refused",
    "connect",
    "tls",
    "sign_in",
    "sender_refused",
    "recipient_refused",
    "message_refused",
    "timeout",
    "daily_limit",
    "settings_refused",
    "settings_unreadable",
    "protocol",
  ];
  expect(new Set(known.map((r) => reasonOf(r).what)).size).toBe(known.length);
  for (const unknown of [undefined, "other", "constructor"]) expect(reasonOf(unknown)).toEqual(reasonOf("protocol"));
});
it("never calls an email without an answer in time unsent", () => {
  expect(mayArrive("timeout")).toBe(true);
  expect(mayArrive("connect")).toBe(false);
});
