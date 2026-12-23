// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import {
  followOperation,
  gitPlace,
  operationProblem,
  problemOf,
  problemText,
  readSides,
  SIDE_MAX_BYTES,
  sideText,
  type GitOperation,
  type GitProblem,
} from "./git.ts";

const op = (state: string, error?: GitOperation["error"]): GitOperation =>
  ({ id: "gop_1", kind: "push", state, started_at: "2026-12-18T10:00:00Z", error }) as GitOperation;
const problem = (p: Partial<GitProblem>): GitProblem => ({ code: "", message: "", paths: [], recovered: [], ...p });

describe("a notebook's place in a working copy", () => {
  it("is the folder under git/ of the person's own files, and the path in the repository", () => {
    expect(gitPlace("me.files", "git/shop/etl/daily.ipynb")).toEqual({ folder: "shop", inRepo: "etl/daily.ipynb" });
  });

  it("is none outside git/, for a file directly in git/, and in a shared volume", () => {
    expect(gitPlace("me.files", "reports/git/daily.ipynb")).toBeUndefined();
    expect(gitPlace("me.files", "git/daily.ipynb")).toBeUndefined();
    expect(gitPlace("me.files", "git//daily.ipynb")).toBeUndefined();
    expect(gitPlace("main.files", "git/shop/daily.ipynb")).toBeUndefined();
  });
});

describe("following an operation", () => {
  afterEach(() => vi.restoreAllMocks());
  const answers = (...list: (GitOperation | ApiError)[]) =>
    vi.spyOn(api, "GET").mockImplementation((async () => {
      const a = list.shift();
      if (a instanceof ApiError) throw a;
      return { data: a, response: new Response() };
    }) as never);
  const now = () => Promise.resolve();

  it("reads until it ended, over a read that failed on the way", async () => {
    const get = answers(op("running"), new ApiError(503, undefined), op("done"));
    expect((await followOperation("w", "c", op("queued"), () => true, now))?.state).toBe("done");
    expect(get).toHaveBeenCalledTimes(3);
  });

  it("gives up on a refused read and after ten failures in a row", async () => {
    answers(new ApiError(404, undefined));
    await expect(followOperation("w", "c", op("queued"), () => true, now)).rejects.toMatchObject({ status: 404 });
    vi.restoreAllMocks();
    const get = answers(...Array.from({ length: 12 }, () => new ApiError(502, undefined)));
    await expect(followOperation("w", "c", op("queued"), () => true, now)).rejects.toMatchObject({ status: 502 });
    expect(get).toHaveBeenCalledTimes(10);
  });

  it("stops when the page is gone and reads nothing for an ended one", async () => {
    const get = answers();
    expect(await followOperation("w", "c", op("running"), () => false, now)).toBeUndefined();
    expect((await followOperation("w", "c", op("failed"), () => true, now))?.state).toBe("failed");
    expect(get).not.toHaveBeenCalled();
  });
});

describe("a Git problem", () => {
  it("comes from a refused start, with the name in class or code, and its paths", () => {
    const body = (code: string, cls: string) =>
      new ApiError(409, {
        code,
        class: cls,
        message: "x",
        support_id: "0".repeat(32),
        details: { paths: ["a.sql", 3] },
      } as never);
    expect(problemOf(body("conflict", "KRISHIV_GIT_LOCAL_CHANGES"))).toMatchObject({
      code: "KRISHIV_GIT_LOCAL_CHANGES",
      paths: ["a.sql"],
    });
    expect(problemOf(body("KRISHIV_GIT_CONFLICTS", "conflict")).code).toBe("KRISHIV_GIT_CONFLICTS");
    expect(problemOf(new TypeError("network"))).toEqual(problem({}));
  });

  it("comes from an operation that failed, and not from one that is done", () => {
    expect(operationProblem(op("done"))).toBeUndefined();
    const p = operationProblem(op("failed", { code: "KRISHIV_GIT_PUSH_REJECTED", message: "rejected" }));
    expect(problemText(p!).text).toBe("The remote has new commits: pull first.");
  });

  it("counts the files to settle, and passes on the remote's reason", () => {
    expect(problemText(problem({ code: "KRISHIV_GIT_CONFLICTS", paths: ["a"] })).text).toBe("Settle 1 file first.");
    expect(problemText(problem({ code: "KRISHIV_GIT_CONFLICTS", paths: ["a", "b"] })).text).toBe(
      "Settle 2 files first.",
    );
    expect(problemText(problem({ code: "KRISHIV_GIT_REMOTE_REFUSED", message: "protected branch" })).reason).toBe(
      "protected branch",
    );
    expect(problemText(problem({ code: "KRISHIV_GIT_AUTH_FAILED", message: "raw" })).reason).toBeUndefined();
    expect(problemText(problem({ code: "NEW", message: "raw" })).reason).toBe("raw");
  });
});

describe("a conflict's side", () => {
  it("is a notebook's sources, and any other or unreadable file as it is", () => {
    const nb = JSON.stringify({ cells: [{ source: ["a\n", "b"] }, { source: "c" }, {}] });
    expect(sideText(nb, "x.ipynb")).toBe("a\nb\n\nc\n\n");
    expect(sideText(nb, "x.json")).toBe(nb);
    expect(sideText("<<<<<<< mine", "x.ipynb")).toBe("<<<<<<< mine");
    expect(sideText("{}", "x.ipynb")).toBe("{}");
  });
});

describe("the two sides of a conflict", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("are held to the size limit where no size is said", async () => {
    vi.spyOn(api, "POST").mockResolvedValue({ data: { ticket: "t" }, response: new Response() } as never);
    vi.stubGlobal(
      "fetch",
      async (req: Request) => new Response(req.url.includes("mine") ? "x".repeat(SIDE_MAX_BYTES + 1) : "y"),
    );
    const side = (p: string) => ({ relay_path: p }) as never;
    const read = await readSides("ws", "gco", {
      path: "a.sql",
      mine: side("http://relay.test/k/mine"),
      theirs: side("http://relay.test/k/theirs"),
    } as never);
    expect(read).toEqual({ mine: { kind: "large" }, theirs: { kind: "text", text: "y" } });
  });
});
