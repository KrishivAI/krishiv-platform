// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  check,
  definitionOf,
  emptyJobForm,
  emptyTask,
  emptyTrigger,
  problemsUnder,
  serverProblems,
  unclaimed,
  type JobFormValues,
} from "./form";
import { rebase } from "./rebase.ts";
import { jobForm, patchOf } from "./saved.ts";
import { afterChoices, removeTask, settleKeys } from "./steps.ts";
import type { Job } from "./model";

const JOB: Job = {
  id: "job_1",
  name: "daily_device_stats",
  current_version: 3,
  version: 7,
  paused: false,
  owner: { kind: "person", id: "usr_1" },
  run_as: { kind: "person", id: "usr_1" },
  managed_by: "console",
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-01T00:00:00Z",
  definition: {
    tasks: [
      { key: "extract", kind: "sql", statements: ["SELECT 1", "SELECT 2"] },
      {
        key: "aggregate",
        kind: "python",
        file: "jobs/aggregate.py",
        after: ["extract"],
        retries: 1,
        timeout_seconds: 3600,
      },
    ],
    triggers: [{ kind: "cron", expression: "0 2 * * *", time_zone: "Asia/Kolkata", overlap: "skip" }],
    parameters: { "run.date": "yesterday" },
  },
};

const form = (edit: (v: JobFormValues) => void = () => {}): JobFormValues => {
  const v = jobForm(JOB);
  edit(v);
  return v;
};

describe("jobForm and definitionOf", () => {
  it("read a job's definition and send it back the same, with the server's defaults spelled out", () => {
    expect(definitionOf(jobForm(JOB))).toEqual({
      tasks: [
        {
          key: "extract",
          kind: "sql",
          statements: ["SELECT 1", "SELECT 2"],
          after: [],
          retries: 0,
          retry_backoff_seconds: 30,
          timeout_seconds: null,
        },
        {
          key: "aggregate",
          kind: "python",
          file: "jobs/aggregate.py",
          after: ["extract"],
          retries: 1,
          retry_backoff_seconds: 30,
          timeout_seconds: 3600,
        },
      ],
      triggers: [{ kind: "cron", expression: "0 2 * * *", time_zone: "Asia/Kolkata", overlap: "skip" }],
      parameters: { "run.date": "yesterday" },
      timeout_seconds: null,
      compute: "auto",
    });
  });
  it("show a time limit in minutes and send it in seconds", () => {
    expect(jobForm(JOB).tasks[1]?.timeoutMin).toBe("60");
    expect(definitionOf(form((v) => (v.timeoutMin = "1.5"))).timeout_seconds).toBe(90);
  });
  it("leave out a SQL task's empty statement boxes", () => {
    const v = form((v) => v.tasks[0]?.statements.push("  "));
    expect(definitionOf(v).tasks[0]?.statements).toEqual(["SELECT 1", "SELECT 2"]);
  });
  it("start a new job with one SQL task, no schedule and no compute chosen yet", () => {
    expect(emptyJobForm()).toMatchObject({ tasks: [{ key: "main", kind: "sql" }], triggers: [], compute: "" });
    expect(definitionOf(emptyJobForm()).compute).toBe("auto");
  });
});

describe("check", () => {
  it("finds nothing in a saved job", () => {
    expect(check(jobForm(JOB))).toEqual({});
  });
  it("puts each problem at the server's pointer", () => {
    const p = check(
      form((v) => {
        v.name = " ";
        v.tasks[0]!.key = "Extract";
        v.tasks[0]!.retries = "11";
        v.tasks[1]!.file = "";
        v.tasks[1]!.timeoutMin = "0";
      }),
    );
    expect(Object.keys(p).sort()).toEqual([
      "/definition/tasks/0/key",
      "/definition/tasks/0/retries",
      "/definition/tasks/1/after/0",
      "/definition/tasks/1/file",
      "/definition/tasks/1/timeout_seconds",
      "/name",
    ]);
  });
  it("names a key used twice at the later task, and a task that follows itself", () => {
    const p = check(
      form((v) => {
        v.tasks[1]!.key = "extract";
        v.tasks[1]!.after = ["extract"];
      }),
    );
    expect(Object.keys(p)).toEqual(["/definition/tasks/1/key", "/definition/tasks/1/after/0"]);
  });
  it("stops at more than 10 schedules and at a compute the server cannot read", () => {
    const p = check(
      form((v) => {
        for (let i = 0; i < 10; i++) v.triggers.push({ ...v.triggers[0]! });
        v.compute = "shared:";
      }),
    );
    expect(Object.keys(p)).toEqual(["/definition/triggers", "/definition/compute"]);
    for (const compute of ["", "auto", " shared:etl ", "job:small"])
      expect(check(form((v) => (v.compute = compute)))).toEqual({});
  });
  it("finds a cycle only once the rest is valid", () => {
    const loop = form((v) => (v.tasks[0]!.after = ["aggregate"]));
    expect(Object.keys(check(loop))).toEqual(["/definition/tasks/0/after"]);
    loop.name = "";
    expect(Object.keys(check(loop))).toEqual(["/name"]);
  });
  it("asks for a statement, a schedule's text and parameter names, but leaves cron to the server", () => {
    const p = check(
      form((v) => {
        v.tasks[0]!.statements = [" "];
        v.triggers[0]!.expression = "";
        v.triggers.push({ expression: "0 25 * * *", timeZone: "Mars/Olympus", overlap: "skip" });
        v.parameters.push({ name: "run.date", value: "today" }, { name: "", value: "x" });
      }),
    );
    expect(Object.keys(p)).toEqual([
      "/definition/tasks/0/statements",
      "/definition/triggers/0/expression",
      "/definition/parameters/1",
      "/definition/parameters/2",
    ]);
  });
});

describe("server problems", () => {
  it("are read by pointer, a bare field as a pointer too, and anything else is skipped", () => {
    expect(
      serverProblems([
        { field: "/definition/triggers/0/time_zone", problem: "unknown time zone" },
        { field: "name", problem: "is taken" },
        { field: 3 },
        "x",
      ]),
    ).toEqual({ "/definition/triggers/0/time_zone": "unknown time zone", "/name": "is taken" });
    expect(serverProblems({ limit: 3 })).toEqual({});
  });
  it("of a list field include those of its items", () => {
    const p = { "/definition/tasks/1/after/0": "a", "/definition/tasks/1/after": "b", "/definition/tasks/10/key": "c" };
    expect(problemsUnder(p, "/definition/tasks/1/after")).toEqual(["a", "b"]);
  });
});

describe("unclaimed", () => {
  it("is every problem the form has no field for", () => {
    const v = form(() => undefined);
    const drawn = [
      "/name",
      "/definition/tasks",
      "/definition/tasks/0/kind",
      "/definition/tasks/0/statements/1",
      "/definition/tasks/1/file",
      "/definition/tasks/1/after/0",
      "/definition/triggers",
      "/definition/triggers/0/time_zone",
      "/definition/compute",
    ];
    const not = [
      "/definition",
      "/run_as",
      "/definition/tasks/0/file",
      "/definition/tasks/1/run_if",
      "/definition/tasks/7/key",
      "/definition/triggers/0/overlap",
      "/definition/parameters/run.date",
    ];
    const p = Object.fromEntries([...drawn, ...not].map((k) => [k, "x"]));
    expect(unclaimed(p, v).map(([k]) => k)).toEqual(not);
  });
});

describe("patchOf", () => {
  it("sends nothing when nothing changed", () => {
    expect(patchOf(jobForm(JOB), JOB)).toEqual({});
  });
  it("sends a rename alone, so it makes no version", () => {
    expect(
      patchOf(
        form((v) => (v.name = "device_stats")),
        JOB,
      ),
    ).toEqual({ name: "device_stats" });
  });
  it("sends a changed definition whole", () => {
    const patch = patchOf(
      form((v) => (v.tasks[0]!.retries = "2")),
      JOB,
    );
    expect(Object.keys(patch)).toEqual(["definition"]);
    expect(patch.definition?.tasks).toHaveLength(2);
  });
});

describe("task list edits", () => {
  it("offer the valid keys of the tasks that do not wait for this one", () => {
    const v = form((v) => v.tasks.push(emptyTask("Bad key"), emptyTask("other")));
    expect(afterChoices(v, 0)).toEqual(["other"]);
    expect(afterChoices(v, 1)).toEqual([v.tasks[0]!.key, "other"]);
    // Through another task too, and a circle that was saved ends.
    v.tasks[3]!.after = ["aggregate"];
    expect(afterChoices(v, 0)).toEqual([]);
    v.tasks[0]!.after = ["other"];
    expect(afterChoices(v, 0)).toEqual([]);
  });
  it("keep the graph when a key is renamed", () => {
    const v = form();
    v.tasks[0]!.key = "load";
    settleKeys(v);
    expect(v.tasks[1]?.after).toEqual(["load"]);
  });
  it("leave the lists alone while two tasks have one key, and follow once that is corrected", () => {
    const v = form();
    v.tasks.push({ ...structuredClone(v.tasks[1]!), key: "check", known: "check", after: ["aggregate"] });
    v.tasks[0]!.key = "aggregate";
    settleKeys(v);
    expect(v.tasks.map((t) => t.after)).toEqual([[], ["extract"], ["aggregate"]]);
    v.tasks[0]!.key = "load";
    settleKeys(v);
    expect(v.tasks.map((t) => t.after)).toEqual([[], ["load"], ["aggregate"]]);
    // A second rename in a row follows too.
    v.tasks[0]!.key = "fetch";
    settleKeys(v);
    expect(v.tasks[1]?.after).toEqual(["fetch"]);
  });
  it("keep the other tasks' lists when a task with a key typed twice is removed", () => {
    const v = form();
    v.tasks.push({ ...structuredClone(v.tasks[1]!), key: "extract", known: "check", after: [] });
    settleKeys(v);
    removeTask(v, 2);
    expect(v.tasks[1]?.after).toEqual(["extract"]);
  });
  it("send back a task's run_if, which the form does not show, while it follows a task", () => {
    const saved = structuredClone(JOB);
    saved.definition.tasks[1]!.run_if = "any_failed";
    const v = jobForm(saved);
    v.tasks[0]!.retries = "2";
    expect(patchOf(v, saved).definition?.tasks[1]?.run_if).toBe("any_failed");
    v.tasks[1]!.after = [];
    expect(definitionOf(v).tasks[1]).not.toHaveProperty("run_if");
  });
  it("send back a SQL task's capture_result, which the form does not show", () => {
    const saved = structuredClone(JOB);
    saved.definition.tasks[0]!.capture_result = true;
    const v = jobForm(saved);
    v.tasks[0]!.retries = "2";
    expect(patchOf(v, saved).definition?.tasks[0]?.capture_result).toBe(true);
    v.tasks[0]!.kind = "python";
    expect(definitionOf(v).tasks[0]).not.toHaveProperty("capture_result");
  });
  it("send back a run_job task's job and parameters", () => {
    const saved = structuredClone(JOB);
    saved.definition.tasks[1] = { key: "child", kind: "run_job", job: "nightly", parameters: { day: "today" } };
    const v = jobForm(saved);
    expect(patchOf(v, saved)).toEqual({});
    expect(definitionOf(v).tasks[1]).toMatchObject({ job: "nightly", parameters: { day: "today" } });
  });
  it("send back what the form does not show of the definition, such as when the job pauses itself", () => {
    for (const pause_after_failures of [0, 20]) {
      const saved = { ...JOB, definition: { ...JOB.definition, pause_after_failures } };
      const v = jobForm(saved);
      expect(patchOf(v, saved)).toEqual({});
      v.timeoutMin = "5";
      expect(patchOf(v, saved).definition).toMatchObject({ pause_after_failures, timeout_seconds: 300 });
    }
  });
  it("send back a container task as it was saved", () => {
    const saved = structuredClone(JOB);
    const container = { image: "registry.example/tool@sha256:00", command: ["tool", "--day", "today"] };
    saved.definition.tasks[1] = { key: "export", kind: "container", after: ["extract"], ...container };
    const v = jobForm(saved);
    v.tasks[0]!.retries = "2";
    expect(check(v)).toEqual({});
    expect(patchOf(v, saved).definition?.tasks[1]).toMatchObject({ kind: "container", ...container });
    const p = { "/definition/tasks/1/image": "pin the image by its digest" };
    expect(unclaimed(p, v)).toEqual(Object.entries(p));
    v.tasks[1]!.kind = "sql";
    expect(definitionOf(v).tasks[1]).not.toHaveProperty("image");
  });
  it("drop a removed task from every after list", () => {
    const v = form();
    removeTask(v, 0);
    expect(v.tasks.map((t) => [t.key, t.after])).toEqual([["aggregate", []]]);
  });
});

describe("a condition task and a task on its branch", () => {
  const form = (): JobFormValues => ({
    ...emptyJobForm(),
    name: "n",
    tasks: [
      emptyTask("load"),
      { ...emptyTask("check"), kind: "condition", expression: "params.a == 'b'", after: ["load"] },
      { ...emptyTask("full"), statements: ["SELECT 1"], after: ["check"], when: { check: true } },
    ],
  });

  it("are sent back with the expression and `when`", () => {
    const [, check, full] = definitionOf(form()).tasks;
    expect(check).toMatchObject({ kind: "condition", expression: "params.a == 'b'" });
    expect(check).not.toHaveProperty("statements");
    expect(full?.when).toEqual({ check: true });
  });

  it("come back from a saved job with nothing to send", () => {
    const saved = structuredClone(JOB);
    saved.definition = definitionOf(form());
    const v = jobForm(saved);
    expect(v.tasks[1]).toMatchObject({ kind: "condition", expression: "params.a == 'b'" });
    expect(v.tasks[2]?.when).toEqual({ check: true });
    expect(patchOf(v, saved)).toEqual({});
  });

  it("keep `when` on a renamed condition and drop it with the dependency", () => {
    const v = form();
    v.tasks[1]!.key = "gate";
    settleKeys(v);
    expect(definitionOf(v).tasks[2]?.when).toEqual({ gate: true });
    v.tasks[2]!.after = [];
    expect(definitionOf(v).tasks[2]).not.toHaveProperty("when");
  });
});

describe("triggers that are no schedule", () => {
  // The API's schema names only `cron`; the server has these too.
  const events = [
    { kind: "file_arrived", path: "/Volumes/main/sales/in", glob: "*.csv", min_interval_seconds: 60 },
    { kind: "job_finished", job: "job_nightly", states: ["succeeded"] },
  ] as unknown as NonNullable<Job["definition"]["triggers"]>;

  it.each(events)("$kind is kept as saved, also when something else changes", (event) => {
    const job: Job = { ...JOB, definition: { ...JOB.definition, triggers: [event] } };
    const v = jobForm(job);
    expect(check(v)).toEqual({});
    expect(patchOf(v, job)).toEqual({});
    v.timeoutMin = "5";
    v.triggers.push(emptyTrigger("UTC"));
    expect(patchOf(v, job).definition?.triggers).toEqual([
      event,
      { kind: "cron", expression: "0 2 * * *", time_zone: "UTC", overlap: "skip" },
    ]);
  });
});

describe("an ingest task", () => {
  const ingest = {
    source: { connection: "shop_db" },
    into: "main.shop",
    streams: [{ table: "public.orders", mode: "full" }],
  };
  const job: Job = { ...JOB, definition: { tasks: [{ key: "load_shop", kind: "ingest", ingest }] } };

  it("keeps its kind and its definition through the form", () => {
    const v = jobForm(job);
    expect(v.tasks[0]?.kind).toBe("ingest");
    expect(check(v)).toEqual({});
    expect(definitionOf(v).tasks[0]).toMatchObject({ kind: "ingest", ingest });
    expect(patchOf(v, job)).toEqual({});
  });

  it("drops the definition when the task becomes another kind", () => {
    const v = jobForm(job);
    const [task] = v.tasks;
    if (task) Object.assign(task, { kind: "sql", statements: ["SELECT 1"] });
    expect(definitionOf(v).tasks[0]).not.toHaveProperty("ingest");
  });

  it("leaves the server's problems under the definition to be shown above the form", () => {
    const p = { "/definition/tasks/0/ingest/into": "name the target schema" };
    expect(unclaimed(p, jobForm(job))).toEqual(Object.entries(p));
  });
});

describe("a saved for_each task", () => {
  it("is sent back with its items, concurrency and nested task", () => {
    const each = {
      key: "each",
      kind: "for_each",
      after: ["load"],
      items: { task: "load", value: "days" },
      concurrency: 4,
      task: {},
    };
    const tasks = [{ key: "load", kind: "sql", statements: ["SELECT 1"] }, each];
    const job = { ...JOB, definition: { tasks } } as unknown as typeof JOB;
    const v = jobForm(job);
    expect(definitionOf(v).tasks[1]).toMatchObject(each);
    expect(definitionOf(v).tasks[1]).not.toHaveProperty("statements");
    expect(check(v)).toEqual({});
  });
});

describe("settleKeys", () => {
  it("reads the same step when two swap their names here, and leaves what is in quotes", () => {
    const v = form((f) => {
      f.tasks = [emptyTask("one"), emptyTask("two"), emptyTask("ok")];
      f.tasks.forEach((t) => (t.saved = { key: t.key }));
      Object.assign(f.tasks[2]!, { kind: "condition", after: ["one", "two"] });
    });
    v.tasks[2]!.expression = `tasks.one.state == 'tasks.one' && "a\\"tasks.two" != tasks . two.values.one`;
    v.tasks[0]!.key = "two";
    v.tasks[1]!.key = "one";
    settleKeys(v);
    expect(v.tasks[2]!.expression).toBe(`tasks.two.state == 'tasks.one' && "a\\"tasks.two" != tasks . one.values.one`);
  });
});

describe("rebase: a save after someone else's", () => {
  type Task = Job["definition"]["tasks"][number];
  const sql = (key: string, more: object = {}) =>
    ({ key, kind: "sql", statements: [`SELECT '${key}'`], ...more }) as Task;
  const cond = (key: string, up: string, more: object = {}) =>
    ({ key, kind: "condition", expression: `tasks.${up}.state == 'succeeded'`, after: [up], ...more }) as Task;
  const on = (ok: string, more: object = {}) => ({ after: [ok], when: { [ok]: true }, ...more });
  const jobOf = (tasks: Task[], more: object = {}): Job =>
    structuredClone({ ...JOB, definition: { ...JOB.definition, tasks, ...more } });
  /** What a save would send, of an edit of `was` on `now`; the edit must go with it. */
  const merged = (was: Job, now: Job, edit: (v: JobFormValues) => void) => {
    const out = rebase(edited(was, edit), was, now);
    expect(out.load).toBeUndefined();
    return definitionOf(out.values as JobFormValues);
  };
  const edited = (was: Job, edit: (v: JobFormValues) => void) => {
    const v = jobForm(was);
    edit(v);
    settleKeys(v);
    return v;
  };
  /** The steps, or other parts, that the person is asked about. */
  const asked = (was: Job, now: Job, edit: (v: JobFormValues) => void) => {
    const v = edited(was, edit);
    const typed = structuredClone(v);
    const out = rebase(v, was, now);
    expect(out.values).toBeUndefined();
    expect(out.load).toBe("Drop mine, load the saved job");
    expect(v).toEqual(typed);
    return /These differ: (.*?)\. Copy/.exec(out.said)?.[1];
  };
  const step = (v: JobFormValues, key: string) => v.tasks.find((t) => t.saved?.key === key)!;

  const WAS = jobOf([sql("up"), cond("ok", "up"), sql("load", on("ok")), sql("other")]);
  const changed = (edit: (tasks: Task[]) => void, more: object = {}) => {
    const tasks = structuredClone(WAS.definition.tasks);
    edit(tasks);
    return jobOf(tasks, more);
  };

  it("sends a new name alone, and none of the older definition", () => {
    const fresh = changed((t) => (t[3]!.run_if = "all_done"), { pause_after_failures: 5, timeout_seconds: 900 });
    const out = rebase({ ...jobForm(WAS), name: "renamed" }, WAS, fresh);
    expect(patchOf(out.values as JobFormValues, fresh)).toEqual({ name: "renamed" });
    expect(out.said).toContain("Your changes are still here");
  });
  it("keeps their name when only a step was changed here, and asks when both gave another", () => {
    const fresh = { ...WAS, name: "theirs" };
    expect(
      rebase(
        edited(WAS, (v) => (step(v, "up").retries = "7")),
        WAS,
        fresh,
      ).values?.name,
    ).toBe("theirs");
    expect(asked(WAS, fresh, (v) => (v.name = "mine"))).toBe("the job's name");
  });
  it("puts a step changed here beside one they changed, one they added and one they removed", () => {
    const now = changed((t) => {
      t[3]!.retries = 4;
      t.splice(1, 0, sql("new", { after: ["up"] }));
    });
    const out = merged(WAS, now, (v) => (step(v, "load").retries = "3"));
    expect(out.tasks.map((t) => [t.key, t.retries])).toEqual([
      ["up", 0],
      ["new", 0],
      ["ok", 0],
      ["load", 3],
      ["other", 4],
    ]);
    expect(out.tasks[3]).toMatchObject(on("ok"));
    const less = merged(
      WAS,
      changed((t) => t.pop()),
      (v) => (step(v, "load").retries = "3"),
    );
    expect(less.tasks.map((t) => t.key)).toEqual(["up", "ok", "load"]);
  });
  it("puts a step added, renamed or removed here on a change they made to another one", () => {
    const now = changed((t) => (t[0]!.retries = 4));
    const out = merged(WAS, now, (v) => {
      step(v, "ok").key = "check";
      v.tasks.splice(3, 1, { ...emptyTask("mine"), statements: ["SELECT 1"], after: ["up"] });
    });
    expect(out.tasks.map((t) => [t.key, t.retries])).toEqual([
      ["up", 4],
      ["check", 0],
      ["load", 0],
      ["mine", 0],
    ]);
    expect(out.tasks[2]).toMatchObject(on("check"));
  });
  it("takes a change that both made alike once, and blanks around a text for no change", () => {
    const now = changed((t) => {
      t[2]!.retries = 3;
      t[0]!.statements = ["SELECT 9"];
    });
    const out = merged(WAS, now, (v) => {
      step(v, "load").retries = "3";
      step(v, "up").statements = ["SELECT 'up'\n", ""];
      v.timeoutMin = ` ${v.timeoutMin}`;
    });
    expect(out).toEqual(definitionOf(jobForm(now)));
  });

  it.each<[string, (t: Task[]) => void]>([
    ["changed it too", (t) => (t[2]!.retries = 9)],
    ["removed it", (t) => t.splice(2, 1)],
    ["made it another kind", (t) => (t[2] = { key: "load", kind: "run_job", job: "other", ...on("ok") } as Task)],
    ["put it on the other branch", (t) => (t[2]!.when = { ok: false })],
  ])("asks about a step changed here when they %s", (_, edit) => {
    expect(asked(WAS, changed(edit), (v) => (step(v, "load").statements = ["SELECT 3"]))).toBe("step load");
  });
  it("asks about a step changed here that they gave another name, whatever else they have", () => {
    for (const more of [[], [sql("load")], [sql("copy")]]) {
      const now = changed((t) => t.splice(2, 1, sql("fetch", on("ok")), ...more));
      expect(asked(WAS, now, (v) => (step(v, "load").statements = ["SELECT 3"]))).toBe("step load");
    }
  });
  it("asks about a step removed here that they changed, or that a step of theirs follows by now", () => {
    const drop = (v: JobFormValues) => removeTask(v, 3);
    expect(
      asked(
        WAS,
        changed((t) => (t[3]!.retries = 9)),
        drop,
      ),
    ).toBe("step other");
    expect(
      asked(
        WAS,
        changed((t) => (t[0]!.after = ["other"])),
        drop,
      ),
    ).toContain("step other");
  });
  it("asks about a step removed here that they may have given another name, and not when they only removed it", () => {
    const drop = (v: JobFormValues) => removeTask(v, 3);
    const renamed = changed((t) => t.splice(3, 1, sql("more", { statements: ["SELECT 'other'"] })));
    expect(asked(WAS, renamed, drop)).toBe("step other");
    // By the name of a step they removed: to the form that one only changed.
    const reused = changed((t) => t.splice(2, 2, sql("load", { ...on("ok"), statements: ["SELECT 'other'"] })));
    expect(asked(WAS, reused, drop)).toBe("step other");
    const gone = changed((t) => t.pop());
    expect(merged(WAS, gone, drop).tasks.map((t) => t.key)).toEqual(["up", "ok", "load"]);
  });
  it("asks about a parameter removed on one side that may have another name on the other", () => {
    const of = (parameters: object) => changed(() => undefined, { parameters });
    const was = of({ a: "1", b: "2" });
    expect(asked(was, of({ a: "1", c: "2" }), (v) => v.parameters.splice(1, 1))).toBe("parameter b");
    expect(asked(was, of({ a: "1" }), (v) => (v.parameters[1]!.name = "c"))).toBe("parameter b");
    expect(asked(was, of({ a: "2" }), (v) => v.parameters.splice(1, 1))).toBe("parameter b");
    expect(asked(was, of({ a: "1" }), (v) => (v.parameters = [{ ...v.parameters[1]!, name: "a" }]))).toBe(
      "parameter b",
    );
    // Both gave it the same name.
    const alike = merged(was, of({ a: "1", c: "2" }), (v) => (v.parameters[1]!.name = "c"));
    expect(alike.parameters).toMatchObject({ a: "1", c: "2" });
  });
  it("asks about one name that both gave to a step", () => {
    const now = changed((t) => t.push(sql("new", on("ok"))));
    const mine = (v: JobFormValues) => v.tasks.push({ ...emptyTask("new"), statements: ["SELECT 1"], after: ["ok"] });
    expect(asked(WAS, now, mine)).toBe("step new");
    expect(asked(WAS, now, (v) => (step(v, "other").key = "new"))).toBe("step new");
  });

  it.each<[string, (t: Task[]) => void]>([
    ["changed the condition before it", (t) => Object.assign(t[1]!, { expression: "1 = 1" })],
    [
      "gave the condition before it another name",
      (t) => (t.splice(1, 1, cond("ready", "up")), (t[2]!.after = ["ready"]), (t[2]!.when = { ready: true })),
    ],
    ["made the condition before it another kind", (t) => ((t[1] = sql("ok", { after: ["up"] })), delete t[2]!.when)],
    ["took the condition before it out", (t) => (t.splice(1, 1), (t[1] = sql("load")))],
    [
      "changed when the step before the condition runs",
      (t) => Object.assign(t[0]!, { after: ["other"], run_if: "all_failed" }),
    ],
  ])("asks about a step changed here when they %s", (_, edit) => {
    expect(asked(WAS, changed(edit), (v) => (step(v, "load").statements = ["SELECT 3"]))).toContain("step load");
  });
  it("asks about a step further on, and about a new one, behind a condition they changed", () => {
    const was = jobOf([...WAS.definition.tasks, sql("last", { after: ["load"] })]);
    const now = structuredClone(was);
    Object.assign(now.definition.tasks[1]!, { expression: "1 = 1" });
    expect(asked(was, now, (v) => (step(v, "last").retries = "3"))).toBe("step last and step ok");
    const added = (v: JobFormValues) =>
      v.tasks.push({ ...emptyTask("mine"), statements: ["SELECT 1"], after: ["last"] });
    expect(asked(was, now, added)).toBe("step mine and step ok");
    // What does not stand behind it goes along.
    expect(merged(was, now, (v) => (step(v, "other").retries = "3")).tasks[3]?.retries).toBe(3);
  });
  it("asks about a step they changed behind a condition changed here", () => {
    const now = changed((t) => (t[2]!.statements = ["DROP TABLE t"]));
    expect(asked(WAS, now, (v) => (step(v, "ok").expression = "1 = 1"))).toBe("step load and step ok");
  });
  it("never runs the text typed here without its condition when they made an unguarded copy of it", () => {
    const was = jobOf([sql("prep"), cond("ok", "prep"), sql("src", on("ok"))]);
    const now = jobOf([sql("ready"), cond("ok", "ready"), sql("copy", { statements: ["SELECT 'src'"] })]);
    expect(asked(was, now, (v) => (step(v, "src").statements = ["DELETE FROM t"]))).toContain("step src");
  });
  it("asks when two conditions have each other's name there", () => {
    const was = jobOf([sql("up"), cond("a", "up"), cond("b", "up", { expression: "1 = 2" }), sql("load", on("a"))]);
    const now = structuredClone(was);
    const [, a, b] = now.definition.tasks;
    [a!.key, b!.key] = ["b", "a"];
    expect(asked(was, now, (v) => (step(v, "load").retries = "3"))).toContain("step load");
  });
  it("asks when a step of theirs follows one that has another name here", () => {
    const now = changed((t) => t.push(sql("new", { after: ["other"] })));
    expect(asked(WAS, now, (v) => (step(v, "other").key = "more"))).toBe("step new and step other");
  });
  it("asks when the two changes would have the steps wait for each other", () => {
    const was = jobOf([sql("a"), sql("b")]);
    const now = jobOf([sql("a", { after: ["b"] }), sql("b")]);
    expect(asked(was, now, (v) => (step(v, "b").after = ["a"]))).toBe("step a and step b");
  });
  it("asks about a loop whose list comes from a step renamed here when they changed the loop", () => {
    const loop = (words: string) =>
      ({
        key: "each",
        kind: "for_each",
        after: ["src"],
        items: { task: "src", value: "days" },
        task: { kind: "sql", statements: [words] },
      }) as unknown as Task;
    const was = jobOf([sql("src", { capture_result: true }), loop("SELECT :item")]);
    const now = jobOf([sql("src", { capture_result: true }), loop("SELECT 2")]);
    expect(asked(was, now, (v) => (step(v, "src").key = "days"))).toContain("step each");
  });
  describe("where two steps have each other's name", () => {
    const reading = (of: string) => ({ expression: `tasks.${of}.values.x > 1`, after: ["a", "b"] });
    const was = jobOf([sql("a"), sql("b"), cond("ok", "b", reading("b")), sql("load", on("ok")), sql("c")]);
    const now = (edit: (t: Task[]) => void) => {
      const job = structuredClone(was);
      edit(job.definition.tasks);
      return job;
    };
    const swap = (t: Task[]) =>
      ([t[0], t[1]] = [
        { ...t[1]!, key: "a" },
        { ...t[0]!, key: "b" },
      ]);
    const swapHere = (v: JobFormValues) => {
      const [a, b] = [step(v, "a"), step(v, "b")];
      [a.statements, b.statements] = [b.statements, a.statements];
    };
    it("asks about a condition changed on the other side", () => {
      const turned = reading("a").expression;
      expect(asked(was, now(swap), (v) => (step(v, "ok").expression = turned))).toBe("step ok, step a, and step b");
      const theirs = now((t) => Object.assign(t[2]!, reading("a")));
      expect(asked(was, theirs, swapHere)).toBe("step ok, step a, and step b");
    });
    it("asks about a step behind that condition, and about one that only follows them", () => {
      expect(asked(was, now(swap), (v) => (step(v, "load").retries = "3"))).toBe("step load, step a, and step b");
      const after = jobOf([sql("a"), sql("b"), sql("end", { after: ["a"] })]);
      const swapped = structuredClone(after);
      swap(swapped.definition.tasks);
      // One of them was changed as well.
      swapped.definition.tasks[0]!.statements = ["SELECT 'b', 2"];
      expect(asked(after, swapped, (v) => (step(v, "end").retries = "3"))).toBe("step end and step a");
    });
    it("asks about a step whose values the condition reads, and not about one that it only follows", () => {
      const edit = (i: number) => now((t) => (t[i]!.statements = ["SELECT 9"]));
      const more = (v: JobFormValues) => (step(v, "ok").expression = "tasks.b.values.x > 2");
      expect(asked(was, edit(1), more)).toBe("step ok and step b");
      expect(merged(was, edit(0), more).tasks[0]?.statements).toEqual(["SELECT 9"]);
    });
    it("asks about a loop over the values of one of them", () => {
      const each = {
        key: "each",
        kind: "for_each",
        after: ["a", "b"],
        items: { task: "a", value: "days" },
        task: { kind: "sql", statements: ["SELECT :item"] },
      } as unknown as Task;
      const loop = jobOf([sql("a"), sql("b"), each]);
      const other = structuredClone(loop);
      other.definition.tasks[0]!.statements = ["SELECT 9"];
      expect(asked(loop, other, (v) => (step(v, "each").retries = "3"))).toBe("step each and step a");
    });
    it("puts the swap beside a step that does not follow them", () => {
      const out = merged(was, now(swap), (v) => (step(v, "c").retries = "3"));
      expect(out.tasks.map((t) => t.statements?.[0])).toEqual([
        "SELECT 'b'",
        "SELECT 'a'",
        undefined,
        "SELECT 'load'",
        "SELECT 'c'",
      ]);
    });
  });
  it("knows a condition named constructor", () => {
    const was = jobOf([sql("up"), cond("constructor", "up"), sql("load", { after: ["constructor"] }), sql("other")]);
    const now = structuredClone(was);
    now.definition.tasks[3]!.retries = 2;
    const branch = (v: JobFormValues) => (step(v, "load").retries = "3");
    expect(merged(was, now, branch).tasks.map((t) => t.retries)).toEqual([0, 0, 3, 2]);
    Object.assign(now.definition.tasks[1]!, { expression: "1 = 1" });
    expect(asked(was, now, branch)).toBe("step load and step constructor");
  });
  it("goes on through the next save of someone else", () => {
    const one = changed((t) => (t[3]!.retries = 4));
    const two = changed((t) => ((t[3]!.retries = 4), (t[0]!.retries = 2)));
    const first = rebase(
      edited(WAS, (v) => (step(v, "load").retries = "3")),
      WAS,
      one,
    ).values as JobFormValues;
    const out = definitionOf(rebase(first, one, two).values as JobFormValues);
    expect(out.tasks.map((t) => t.retries)).toEqual([2, 0, 3, 4]);
  });

  it("takes the schedules of the one who changed them, and asks when both did", () => {
    const at = (...hours: string[]) =>
      changed(() => undefined, {
        triggers: hours.map((h) => ({ kind: "cron", expression: `0 ${h} * * *`, time_zone: "UTC", overlap: "skip" })),
      });
    const was = at("1", "2");
    const hours = (d: Job["definition"] | ReturnType<typeof definitionOf>) => d.triggers?.map((t) => t.expression);
    const five = (v: JobFormValues) => (v.triggers[0]!.expression = "0 5 * * * ");
    const now = at("1", "2");
    now.definition.tasks[3]!.retries = 4;
    expect(hours(merged(was, now, five))).toEqual(["0 5 * * *", "0 2 * * *"]);
    expect(hours(merged(was, at("7"), (v) => (step(v, "up").retries = "3")))).toEqual(["0 7 * * *"]);
    expect(hours(merged(was, at("5", "2"), five))).toEqual(["0 5 * * *", "0 2 * * *"]);
    expect(asked(was, at("1", "7"), five)).toBe("the schedules");
    expect(asked(was, at("7", "2"), (v) => v.triggers.splice(0, 1))).toBe("the schedules");
  });
  it("puts parameters together by name, and asks about one that both changed", () => {
    const of = (parameters: object) => changed(() => undefined, { parameters });
    const was = of({ a: "1", b: "1", c: "1" });
    const edit = (v: JobFormValues) => {
      v.parameters[2]!.value = "3";
      v.parameters.splice(1, 1);
      v.parameters.push({ name: "", value: "half typed" }, { name: "", value: "and another" });
    };
    const out = rebase(edited(was, edit), was, of({ a: "2", b: "1", c: "1", constructor: "1" }));
    expect(out.values?.parameters).toEqual([
      { name: "a", value: "2" },
      { name: "c", value: "3" },
      { name: "constructor", value: "1" },
      { name: "", value: "half typed" },
      { name: "", value: "and another" },
    ]);
    expect(asked(was, of({ a: "1", b: "2", c: "2" }), edit)).toBe("parameter b and parameter c");
  });
  it("asks about the time limit and the compute when both changed them", () => {
    const now = changed(() => undefined, { timeout_seconds: 600, compute: "shared:big" });
    expect(merged(WAS, now, (v) => (step(v, "up").retries = "3"))).toMatchObject({ compute: "shared:big" });
    const both = (v: JobFormValues) => Object.assign(v, { timeoutMin: "5", compute: "shared:small" });
    expect(asked(WAS, now, both)).toBe("the job's time limit and the compute");
  });
});
