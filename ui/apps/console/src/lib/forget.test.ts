// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient } from "@tanstack/svelte-query";
import { expect, test } from "vitest";
import { forget } from "./forget.ts";

test("a refused read keeps its error and loses its data, also through a later failure", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const read = (queryFn: () => Promise<string>) => client.fetchQuery({ queryKey: ["one"], queryFn, staleTime: 0 });
  client.setQueryData(["one", "more"], "other");
  await read(() => Promise.resolve("secret"));
  await expect(read(() => Promise.reject(new Error("404")))).rejects.toThrow("404");
  forget(client, ["one"]);
  expect(client.getQueryState(["one"])).toMatchObject({ data: undefined, status: "error", error: new Error("404") });
  await expect(read(() => Promise.reject(new Error("500")))).rejects.toThrow("500");
  expect(client.getQueryData(["one"])).toBeUndefined();
  expect(client.getQueryData(["one", "more"])).toBe("other");
  expect(await read(() => Promise.resolve("again"))).toBe("again");
  expect(client.getQueryData(["one"])).toBe("again");
});
