<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Copy live changes, `/w/{ws}/catalog/__live?connection=…` (the catch-all catalog route shows it and sets its title):
     tables of a PostgreSQL database, or a topic of a Kafka cluster. It asks what to copy and where to, and makes a
     pipeline whose files say so; the editor opens then. The source is touched only by the deploy, which asks again for
     the replication slot that it makes. A PostgreSQL source must pass its setup check first. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as g from "#lib/i18n/gen/catalog.ts";
  import * as n from "#lib/i18n/gen/connectors.ts";
  import * as c from "#lib/i18n/gen/explorer.ts";
  import * as m from "#lib/i18n/gen/livewizard.ts";
  import * as p from "#lib/i18n/gen/pipelines.ts";
  import * as t from "#lib/i18n/gen/states.ts";
  import { createPipeline, pipelineQuery, pipelinesKey } from "#lib/pipelines/queries.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormPage from "#lib/ui/FormPage.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import CodePanel from "./CodePanel.svelte";
  import { canManage } from "./connectors.ts";
  import { connectionQuery } from "./external.ts";
  import {
    kafkaFiles,
    MAX_STREAMS,
    postgresFiles,
    topicTable,
    type PipelineFile,
    type TopicFormat,
  } from "./live-files.ts";
  import SchemaFields from "./SchemaFields.svelte";
  import { readTables } from "./slots.ts";
  import {
    checkRequest,
    isOf,
    newAnswers,
    publicationOf,
    publicationOk,
    refusedOf,
    type Checked,
  } from "./source-setup.ts";
  import SourceFields from "./SourceFields.svelte";
  import SourceSetup from "./SourceSetup.svelte";

  let { ws }: { ws: string } = $props();

  const HOME = "/(app)/w/[ws]/catalog/__connections/[connection]";
  const uid = $props.id();
  const client = useQueryClient();
  const id = $derived(page.url.searchParams.get("connection") ?? "");
  const connection = createQuery(() => ({ ...connectionQuery(ws, id), retry: false, enabled: id !== "" }));
  const caps = createQuery(() => capabilitiesQuery(ws));
  const of = $derived(connection.data);
  const missing = $derived(
    id === "" || (connection.error instanceof ApiError && connection.error.status === 404 && !of),
  );
  const topics = $derived(of?.kind === "kafka");

  /** The form was sent once: what is missing is said from then on. The source's own part can be asked before that. */
  let asked = $state(false);
  let askedSource = $state(false);

  let answers = $state(newAnswers());
  let checked = $state.raw<Checked>();
  const tables = $derived(readTables(answers.tables));
  const many = $derived(tables.tables.length > MAX_STREAMS ? m.many({ count: MAX_STREAMS }) : undefined);
  const sourceOk = $derived(!tables.problem && !many && publicationOk(answers));
  const passed = $derived(checked?.found?.passes === true && isOf(checked, answers));
  const refused = $derived({
    ...refusedOf(checked?.error, checked?.request, checkRequest(answers)),
    ...(many ? { tables: many } : {}),
  });

  let topic = $state("");
  let format = $state<TopicFormat>("plain");
  /** Until the person names the table it is called after the topic. */
  let named = $state<string>();
  const table = $derived(named ?? topicTable(topic, format));

  let catalog = $state("");
  let schema = $state("");
  let given = $state<string>();
  const name = $derived(given ?? (of ? m.nameStart({ name: of.name }).slice(0, 128) : ""));

  const whatOk = $derived(topics ? topic.trim() !== "" && table.trim() !== "" : sourceOk);
  const files = $derived.by((): PipelineFile[] | undefined => {
    if (!of || !whatOk || catalog === "" || schema === "" || name.trim() === "") return undefined;
    const into = { name: name.trim(), catalog, schema, connection: of.name };
    return topics
      ? kafkaFiles(into, topic.trim(), format, table.trim())
      : postgresFiles(into, tables.tables, publicationOf(answers));
  });
  const ready = $derived(files !== undefined && (topics || passed));

  const create = createMutation(() => ({
    mutationFn: (o: { name: string; files: PipelineFile[] }) => createPipeline(ws, o.name, "", o.files),
    onSuccess: async (made) => {
      client.setQueryData(pipelineQuery(ws, made.id).queryKey, made);
      void client.invalidateQueries({ queryKey: [...pipelinesKey(ws), "list"], refetchType: "none" });
      await goto(resolve("/(app)/w/[ws]/pipelines/[pipeline]/edit", { ws, pipeline: made.id }));
    },
  }));
  const taken = $derived(
    create.error instanceof ApiError &&
      create.error.errorClass === "KRISHIV_PIPELINE_NAME_TAKEN" &&
      create.variables?.name === name.trim(),
  );

  let source = $state<HTMLElement>();
  /** The source's fields stand outside the form, which looks for a wrong field only in itself. */
  async function toSource() {
    await tick();
    await tick();
    source?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
  }
  function askSource(): boolean {
    askedSource = true;
    if (!sourceOk) void toSource();
    return sourceOk;
  }
  function check(): boolean {
    asked = true;
    if (!topics) askSource();
    return ready;
  }
</script>

{#snippet where()}
  <section class="k-panel" aria-labelledby="{uid}-where">
    <div class="k-panel-head"><h2 id="{uid}-where">{m.where()}</h2></div>
    <div class="k-panel-body stack">
      <SchemaFields {ws} bind:catalog bind:schema {asked} />
      {#if topics}
        <Field label={m.table()} error={asked && table.trim() === "" ? m.tableNeed() : undefined}>
          {#snippet control(at)}
            <input
              class="k-input"
              autocomplete="off"
              autocapitalize="none"
              spellcheck="false"
              maxlength="255"
              {...at}
              bind:value={() => table, (v) => (named = v)}
            />
          {/snippet}
        </Field>
      {/if}
      <Field label={m.name()} error={asked && name.trim() === "" ? m.nameNeed() : taken ? p.nameTaken() : undefined}>
        {#snippet control(at)}
          <input
            class="k-input"
            autocomplete="off"
            maxlength="128"
            {...at}
            bind:value={() => name, (v) => (given = v)}
          />
        {/snippet}
      </Field>
    </div>
  </section>
{/snippet}
{#snippet unchecked()}
  <p class="k-callout k-callout--warn" role="alert">{m.checkFirst()}</p>
{/snippet}

<div class="k-page">
  <PageHead
    title={of ? (topics ? m.titleTopic({ name: of.name }) : m.title({ name: of.name })) : g.liveTitle()}
    lead={of ? m.lead() : undefined}
    crumbs={[
      { label: c.title(), href: resolve("/(app)/w/[ws]/catalog", { ws }) },
      ...(of ? [{ label: of.name, href: resolve(HOME, { ws, connection: id }) }] : []),
    ]}
  />
  {#if missing}
    <Empty title={n.missing()} body={n.missingBody()} icon="db" />
  {:else if connection.isError && !of}
    <ErrorState read error={connection.error} onRetry={() => connection.refetch()} />
  {:else if caps.isError}
    <ErrorState read error={caps.error} onRetry={() => caps.refetch()} />
  {:else if !of || !caps.data}
    <Loading lines={5} />
  {:else if !topics && of.kind !== "postgres"}
    <Empty title={m.other()} body={m.otherBody()} icon="db" />
  {:else if !caps.data.create.includes("pipeline")}
    <Empty title={m.noCreate()} body={m.noCreateBody()} icon="lock" />
  {:else if !topics && !canManage(of)}
    <Empty title={n.noManage()} body={n.noManageBody()} icon="lock" />
  {:else}
    {#if !topics}
      <div class="k-measure source" bind:this={source}>
        <section class="k-panel" aria-labelledby="{uid}-what">
          <div class="k-panel-head"><h2 id="{uid}-what">{m.what()}</h2></div>
          <div class="k-panel-body stack">
            <SourceFields bind:answers asked={askedSource} {refused} />
          </div>
        </section>
        <SourceSetup {ws} connection={of} bind:answers bind:checked onPage={askSource} />
      </div>
    {/if}
    <FormPage
      {check}
      errors={{ name: taken ? p.nameTaken() : undefined }}
      error={taken ? null : create.error}
      busy={create.isPending}
      notice={asked && files && !topics && !passed ? unchecked : undefined}
      action={create.isPending ? m.making() : m.make()}
      moreTitle={m.files()}
      moreSummary={m.filesLine()}
      onsubmit={async () => files && create.mutateAsync({ name: name.trim(), files })}
    >
      {#if topics}
        <section class="k-panel" aria-labelledby="{uid}-what">
          <div class="k-panel-head"><h2 id="{uid}-what">{m.what()}</h2></div>
          <div class="k-panel-body stack">
            <Field
              label={m.topic()}
              help={m.topicHelp()}
              error={asked && topic.trim() === "" ? m.topicNeed() : undefined}
            >
              {#snippet control(at)}
                <input
                  class="k-input"
                  autocomplete="off"
                  autocapitalize="none"
                  spellcheck="false"
                  maxlength="249"
                  {...at}
                  bind:value={topic}
                />
              {/snippet}
            </Field>
            <Radios
              label={m.format()}
              options={[
                { value: "plain", label: m.formatPlain(), line: m.formatPlainLine() },
                { value: "debezium", label: m.formatDebezium(), line: m.formatDebeziumLine() },
              ]}
              bind:value={format}
            />
          </div>
        </section>
      {/if}
      {@render where()}
      {#snippet more()}
        {#each files ?? [] as file (file.path)}
          <CodePanel title={file.path} code={file.content} />
        {:else}
          <p class="muted">{m.filesNone()}</p>
        {/each}
      {/snippet}
      {#snippet cancel()}<a class="k-btn" href={resolve(HOME, { ws, connection: id })}>{t.cancel()}</a>{/snippet}
    </FormPage>
  {/if}
</div>

<style>
  .source {
    display: grid;
    gap: var(--space-4);
    margin-bottom: var(--space-4);
  }
</style>
