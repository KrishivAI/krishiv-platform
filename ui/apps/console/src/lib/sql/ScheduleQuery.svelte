<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Schedule the query": makes a job of one SQL task from the text as it is now, with one schedule, and asks what
     happens with the rows (`schedule-rows.ts`). The other parts are the job form's own, so a schedule is said and
     checked the same way in both. Loaded when it is first opened. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/jobs/jobs.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { nameParts, lookupQuery } from "#lib/catalog/objects.ts";
  import { qualified } from "#lib/catalog/names.ts";
  import { REST_MS, searchQuery } from "#lib/catalog/namesearch.ts";
  import { NotKnown, pinnedTo } from "#lib/computes/saving.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import ComputeSelect from "#lib/jobs/ComputeSelect.svelte";
  import {
    check,
    definitionOf,
    emptyJobForm,
    emptyTrigger,
    serverProblems,
    type ParameterValues,
    type Problems,
  } from "#lib/jobs/form.ts";
  import { newJobCompute } from "#lib/computes/only.ts";
  import { usableComputesNow } from "#lib/computes/at-save.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import ScheduleFields from "#lib/jobs/ScheduleFields.svelte";
  import { whileOpen } from "./closed.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { zoneChoices, zoneName } from "#lib/zones.ts";
  import { givesRows, ROWS, scheduledStatements, statementsIn, type Rows } from "./schedule-rows.ts";

  let {
    ws,
    sql,
    name,
    parameters = [],
    onclose,
    onscheduled,
  }: {
    ws: string;
    sql: string;
    /** What the job's name starts with. */
    name: string;
    /** The values each run binds, as they were when the window opened. */
    parameters?: ParameterValues[];
    /** `sending`: a request is on its way, so an answer may still come. */
    onclose: (sending: boolean) => void;
    /** `ws`: the id of the workspace the job was made in. */
    onscheduled: (job: { id: string; name: string; expression: string; ws: string }) => void;
  } = $props();

  const AT = "/definition/triggers/0";
  const id = $props.id();
  const client = useQueryClient();
  // The workspace the window was opened in: the job goes there, also when another one has the name by the save.
  let pinned = $state<string>();
  // svelte-ignore state_referenced_locally
  const idIn = pinnedTo(ws);
  // svelte-ignore state_referenced_locally
  void idIn(ws)
    .then((id) => (pinned = id))
    .catch(() => undefined);
  /** Where the lists are read from: what they offer must be there when the job runs. */
  const from = $derived(pinned ?? ws);
  const here = zoneName(Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC");
  const zones = zoneChoices(Intl.supportedValuesOf("timeZone"), [here]);

  const form = emptyJobForm();
  form.triggers = [{ ...emptyTrigger(here), expression: "30 6 * * 1-5" }];
  // svelte-ignore state_referenced_locally
  form.name = name;
  // svelte-ignore state_referenced_locally
  form.parameters = parameters;
  // svelte-ignore state_referenced_locally
  if (form.tasks[0]) form.tasks[0].statements = statementsIn(sql);
  const values = $state(form);
  let tried = $state(false);

  // A text that writes by itself, or gives no rows, is not asked about.
  const asksRows = $derived(givesRows(statementsIn(sql).at(-1) ?? ""));
  let rows = $state<Rows>("replace");
  let table = $state("");
  const needsTable = $derived(asksRows && rows !== "check");
  const ROW_LABELS: Record<Rows, [() => string, () => string]> = {
    replace: [m.rowsReplace, m.rowsReplaceHelp],
    add: [m.rowsAdd, m.rowsAddHelp],
    check: [m.rowsCheck, m.rowsCheckHelp],
  };
  /** Three parts, none empty: a job has no catalog or schema of its own to find a shorter name in. */
  const wholeName = (name: string) => {
    const parts = nameParts(name.trim());
    return parts.length === 3 && parts.every((p) => p.trim() !== "");
  };
  class NoSuchTable extends Error {}

  // The names offered under the field: asked for once the typing rests.
  let typed = $state("");
  $effect(() => {
    const now = table.trim();
    const rest = setTimeout(() => (typed = now), REST_MS);
    return () => clearTimeout(rest);
  });
  const names = createQuery(() => ({
    ...searchQuery(from, typed),
    enabled: needsTable && typed !== "" && pinned !== undefined,
  }));
  const offered = $derived((names.data?.items ?? []).filter((i) => i.kind === "table").map((i) => i.full_name));

  /** The form as it was when it was sent: the table is looked up first, and the fields may change meanwhile. */
  function sentNow() {
    const now = $state.snapshot(values);
    const name = table.trim();
    const task = { ...now.tasks[0]!, statements: scheduledStatements(sql, rows, qualified(...nameParts(name))) };
    return {
      ws,
      table: needsTable ? name : undefined,
      compute: now.compute,
      job: { name: now.name.trim(), definition: definitionOf({ ...now, tasks: [task] }) },
      expression: now.triggers[0]?.expression ?? "",
      onscheduled,
    };
  }
  type Sent = ReturnType<typeof sentNow>;
  let open = $state(true);
  const create = createMutation(() => ({
    mutationFn: async (sent: Sent) => {
      const mine = whileOpen(() => open);
      const id = await idIn(sent.ws);
      if (sent.table !== undefined) {
        await client.fetchQuery({ ...lookupQuery(id, sent.table, "table"), retry: false }).catch((e: unknown) => {
          throw e instanceof ApiError && e.status === 404 ? new NoSuchTable() : e;
        });
      }
      const { definition } = sent.job;
      // Nobody chose: the only compute there is now, as the window shows it.
      const compute = sent.compute || newJobCompute(await usableComputesNow(client, sent.ws, id));
      await mine();
      const job = body(
        await api.POST("/api/v1/w/{ws}/jobs", {
          params: { path: { ws: id } },
          body: { ...sent.job, definition: { ...definition, compute } },
        }),
      );
      return { id: job.id, name: job.name, ws: id };
    },
    onSuccess: (job: { id: string; name: string; ws: string }, sent: Sent) => {
      void client.invalidateQueries({ queryKey: jobKeys.jobs(sent.ws) });
      sent.onscheduled({ ...job, expression: sent.expression });
    },
  }));

  const error = $derived(create.error instanceof ApiError ? create.error : undefined);
  const server = $derived<Problems>(
    error?.errorClass === "KRISHIV_JOB_NAME_TAKEN"
      ? { "/name": m.jobNameTaken() }
      : error?.status === 400
        ? serverProblems(error.body?.details)
        : {},
  );
  const problems = $derived<Problems>({ ...(tried ? check(values) : {}), ...server });
  const tableProblem = $derived(
    !needsTable
      ? undefined
      : tried && !wholeName(table)
        ? m.tableNeeded()
        : create.error instanceof NoSuchTable && create.variables?.table === table.trim()
          ? m.tableMissing()
          : undefined,
  );
  const SHOWN = new Set(["/name", "/definition/compute", `${AT}/expression`, `${AT}/time_zone`]);
  /** What no field here can show. */
  const refused = $derived.by(() => {
    if (problems["/definition/tasks/0/statements"] && sql.trim() === "") return m.emptyText();
    const other = Object.entries(problems).find(([at]) => !SHOWN.has(at));
    if (other) return other[1];
    if (!create.isError || create.error instanceof NoSuchTable || Object.keys(server).length > 0) return "";
    if (create.error instanceof NotKnown) return m.scheduleWhere();
    return error?.status === 403 ? m.scheduleRefused() : (error?.body?.message ?? m.scheduleFailed());
  });

  function submit() {
    tried = true;
    if (Object.keys(check(values)).length === 0 && (!needsTable || wholeName(table))) create.mutate(sentNow());
  }
</script>

<FormDialog
  bind:open
  wide
  title={m.scheduleTitle()}
  action={create.isPending ? m.scheduling() : m.schedule()}
  busy={create.isPending}
  onsubmit={submit}
  onclose={() => onclose(create.isPending)}
  notice={refused ? notice : undefined}
>
  <Field label={m.name()} error={problems["/name"]}>
    {#snippet control(at)}
      <input class="k-input" {...at} bind:value={values.name} autocomplete="off" spellcheck="false" />
    {/snippet}
  </Field>
  {#if values.triggers[0]}
    <div class="sch-when">
      <ScheduleFields
        ws={from}
        id="{id}-when"
        trigger={values.triggers[0]}
        {zones}
        problem={problems[`${AT}/expression`]}
        zoneProblem={problems[`${AT}/time_zone`]}
        overlaps={false}
        onchange={(change) => Object.assign(values.triggers[0] ?? {}, change)}
      />
    </div>
  {/if}
  {#if asksRows}
    <fieldset class="sch-rows">
      <legend class="k-label">{m.rowsTitle()}</legend>
      {#each ROWS as value (value)}
        <label>
          <input
            type="radio"
            name="{id}-rows"
            {value}
            bind:group={rows}
            aria-describedby="{id}-{value}-h"
            aria-labelledby="{id}-{value}"
          />
          <span id="{id}-{value}">{ROW_LABELS[value][0]()}</span>
          <span class="help" id="{id}-{value}-h">{ROW_LABELS[value][1]()}</span>
        </label>
      {/each}
    </fieldset>
    {#if needsTable}
      <Field label={m.table()} help={m.tableHelp()} hint={m.tableHint()} error={tableProblem}>
        {#snippet control(at)}
          <input
            class="k-input"
            {...at}
            bind:value={table}
            list="{id}-tables"
            autocomplete="off"
            autocapitalize="off"
            spellcheck="false"
          />
        {/snippet}
      </Field>
      <datalist id="{id}-tables">
        {#each offered as name (name)}<option value={name}></option>{/each}
      </datalist>
    {/if}
  {/if}
  <ComputeSelect
    {ws}
    {idIn}
    id="{id}-compute"
    value={values.compute}
    problem={problems["/definition/compute"]}
    onchange={(compute) => (values.compute = compute)}
  />
  {#if parameters.length > 0}
    <p class="sch-fixed">
      {m.scheduleValues({ values: parameters.map((p) => `${p.name} = ${p.value}`).join(", ") })}
    </p>
  {/if}
  <p class="sch-fixed">{m.scheduleFixed()}</p>
</FormDialog>

{#snippet notice()}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />
    <p>{refused}</p>
  </div>
{/snippet}
