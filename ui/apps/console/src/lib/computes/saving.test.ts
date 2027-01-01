// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, expect, it, vi } from "vitest";
import { ApiError, workspaceIds } from "#lib/api/client.ts";
import { NotKnown, pinnedTo, savingIn, savingTo } from "./saving";

const X = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const Y = "ws_01jde6x3rgf8xsrbaebxn7q37b";

afterEach(() => vi.restoreAllMocks());

it("a save to a name that no workspace has fails", async () => {
  const idOf = vi.spyOn(workspaceIds, "idOf").mockResolvedValue("acme");
  await expect(savingIn("acme")).rejects.toMatchObject({ status: 404 });
  idOf.mockResolvedValue(X);
  expect(await savingIn("acme")).toBe(X);
});

it("a draft keeps the workspace it was begun in, and looks it up again only after a failure", async () => {
  const idOf = vi.spyOn(workspaceIds, "idOf").mockRejectedValueOnce(new Error("offline")).mockResolvedValue(X);
  const idIn = savingTo();
  await expect(idIn("acme")).rejects.toThrow("offline");
  expect(await idIn("acme")).toBe(X);
  idOf.mockResolvedValue(Y);
  expect(await idIn("acme")).toBe(X);
  expect(await idIn("beta")).toBe(Y);
  expect(await savingTo()("acme")).toBe(Y);
});

it("a window asks once whose the name is, as it opens, and saves nothing when that could not be learnt", async () => {
  const idOf = vi.spyOn(workspaceIds, "idOf").mockResolvedValueOnce(X).mockResolvedValue(Y);
  const known = pinnedTo("acme");
  expect(idOf).toHaveBeenCalledOnce();
  expect([await known("acme"), await known("acme")]).toEqual([X, X]);
  idOf.mockRejectedValueOnce(new Error("offline"));
  const unknown = pinnedTo("acme");
  await expect(unknown("acme")).rejects.toBeInstanceOf(NotKnown);
  await expect(unknown("acme")).rejects.toBeInstanceOf(NotKnown);
  idOf.mockResolvedValue("acme");
  await expect(pinnedTo("acme")("acme")).rejects.toMatchObject({ status: 404 });
});

it.each([401, 403])(
  "a look-up that the server answers with %i keeps that answer, which leads to sign-in",
  async (status) => {
    const ended = new ApiError(status, undefined);
    vi.spyOn(workspaceIds, "idOf").mockRejectedValue(ended);
    await expect(pinnedTo("acme")("acme")).rejects.toBe(ended);
  },
);
