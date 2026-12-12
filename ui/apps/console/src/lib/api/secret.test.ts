// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { MutationObserver, QueryClient } from "@tanstack/svelte-query";
import { describe, expect, it } from "vitest";
import { SECRET } from "./secret";

describe("a secret-bearing mutation", () => {
  it("holds neither the secret it sent nor the one it got back once onSuccess has reset it", async () => {
    const client = new QueryClient();
    let shown = "";
    const observer: MutationObserver<{ secret: string }, Error, { current: string }> = new MutationObserver(client, {
      ...SECRET,
      mutationFn: async () => ({ secret: "kpat_org_SECRET" }),
      onSuccess: (answer) => {
        shown = answer.secret;
        observer.reset();
      },
    });
    const unsubscribe = observer.subscribe(() => {});
    await observer.mutate({ current: "old password" });
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(shown).toBe("kpat_org_SECRET");
    expect(observer.getCurrentResult().data).toBeUndefined();
    expect(observer.getCurrentResult().variables).toBeUndefined();
    expect(
      JSON.stringify(
        client
          .getMutationCache()
          .getAll()
          .map((m) => m.state),
      ),
    ).not.toMatch(/SECRET|old password/);
    unsubscribe();
  });

  it("holds no password after a refusal once onError has reset it", async () => {
    const client = new QueryClient();
    const observer: MutationObserver<void, Error, { current: string }> = new MutationObserver(client, {
      ...SECRET,
      mutationFn: (): Promise<void> => Promise.reject(new Error("wrong_password")),
      onError: () => observer.reset(),
    });
    const unsubscribe = observer.subscribe(() => {});
    await observer.mutate({ current: "old password" }).catch(() => {});
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(observer.getCurrentResult().variables).toBeUndefined();
    expect(
      JSON.stringify(
        client
          .getMutationCache()
          .getAll()
          .map((m) => m.state),
      ),
    ).not.toMatch(/old password/);
    unsubscribe();
  });
});
