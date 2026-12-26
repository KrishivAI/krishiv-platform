<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Register a database, `/w/{ws}/catalog/__connect`. Step 1 picks a connection or makes one
     (its password is a secret's name, never typed here); the connection is then kept in the address, so a reload
     loses nothing. Step 2 tests it and gives the database its catalog name; the server decides what is allowed, so a
     test that says no does not block the button. It ends on the database's own page. While the server takes no catalog
     over a connection (`FOREIGN_CATALOGS_SERVED`), step 1 stands alone and ends on the connection's page. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import {
    connectionBody,
    connectionProblems,
    connectionsQuery,
    nameTaken,
    type Connection,
    type ConnectionField,
    type ConnectionForm,
  } from "#lib/catalog/external.ts";
  import { CONNECTION_TEST_SERVED, FOREIGN_CATALOGS_SERVED } from "#lib/catalog/served.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as c from "#lib/i18n/gen/explorer.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Field from "#lib/ui/Field.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const registering = () => import("#lib/catalog/RegisterDatabase.svelte");

  const ws = $derived(page.params.ws ?? "");
  const uid = $props.id();
  const client = useQueryClient();
  const chosen = $derived(page.url.searchParams.get("connection") ?? "");
  const choose = (id: string) =>
    FOREIGN_CATALOGS_SERVED
      ? // eslint-disable-next-line svelte/no-navigation-without-resolve -- this page resolved, plus its query string
        goto(`${resolve("/(app)/w/[ws]/catalog/__connect", { ws })}?connection=${encodeURIComponent(id)}`)
      : goto(resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: id }));
  const alone = $derived(!FOREIGN_CATALOGS_SERVED && chosen === "");
  const title = $derived(alone ? m.connectNew() : m.connectTitle());
  const intro = $derived.by(() => {
    if (alone) return m.connectIntroAlone();
    if (chosen === "") return m.connectIntro1();
    return CONNECTION_TEST_SERVED ? m.connectIntro2() : m.connectIntro2NoTest();
  });

  // Step 1.
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("connection") ?? false);
  const list = createInfiniteQuery(() => ({ ...connectionsQuery(ws), enabled: chosen === "" }));
  const existing = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  let picked = $state("");
  const making = $derived(picked === "" && canCreate);

  let form = $state<ConnectionForm>({ name: "", host: "", port: "5432", database: "", user: "", secret: "" });
  let problems = $state<ConnectionField[]>([]);
  let element = $state<HTMLFormElement>();
  const focusFirst = async () => {
    await tick();
    element?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
  };
  const FIELDS: Record<ConnectionField, { label: () => string; help: () => string; need: () => string }> = {
    name: { label: m.fieldName, help: m.fieldNameHelp, need: m.needName },
    host: { label: m.fieldHost, help: m.fieldHostHelp, need: m.needHost },
    port: { label: m.fieldPort, help: m.fieldPortHelp, need: m.needPort },
    database: { label: m.fieldDatabase, help: m.fieldDatabaseHelp, need: m.needDatabase },
    user: { label: m.fieldUser, help: m.fieldUserHelp, need: m.needUser },
    secret: { label: m.fieldSecret, help: m.fieldSecretHelp, need: m.needSecret },
  };

  const create = createMutation(() => ({
    mutationFn: async (typed: ConnectionForm) =>
      body(await api.POST("/api/v1/w/{ws}/connections", { params: { path: { ws } }, body: connectionBody(typed) })),
    onSuccess: async (made: Connection) => {
      client.setQueryData(keys.connection(ws, made.id), made);
      void client.invalidateQueries({ queryKey: keys.connections(ws) });
      await choose(made.id);
    },
  }));
  async function first(e: SubmitEvent) {
    e.preventDefault();
    if (!making) {
      if (picked !== "") await choose(picked);
      return;
    }
    problems = connectionProblems(form);
    if (problems.length > 0) await focusFirst();
    else create.mutate({ ...form });
  }

  /** Fields that belong together share a row where there is room. */
  const ROWS: ConnectionField[][] = [["name"], ["host", "port"], ["database", "user"], ["secret"]];
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{f.productName()}</title></svelte:head>

{#snippet field(
  id: string,
  label: string,
  help: string,
  value: string,
  set: (v: string) => void,
  problem: string | undefined,
  short = false,
)}
  <Field id="{uid}-{id}" {label} {help} error={problem} {short}>
    {#snippet control(at)}
      <input
        class="k-input"
        type="text"
        autocomplete="off"
        autocapitalize="none"
        spellcheck="false"
        {...at}
        {value}
        oninput={(e) => set(e.currentTarget.value)}
      />
    {/snippet}
  </Field>
{/snippet}

<div class="k-page">
  <PageHead {title} lead={intro} back={{ href: resolve("/(app)/w/[ws]/catalog", { ws }), label: c.title() }} />

  {#if chosen === ""}
    {#if list.isPending || caps.isPending}
      <Loading lines={5} />
    {:else if list.isError && !list.isFetchNextPageError}
      <ErrorState read error={list.error} onRetry={() => list.refetch()} />
    {:else if caps.isError && !caps.data}
      <!-- Without the answer, "no connection to use" would be a guess: say the check failed. -->
      <ErrorState read error={caps.error} onRetry={() => caps.refetch()} />
    {:else if existing.length === 0 && !canCreate && !list.hasNextPage}
      <Empty title={m.connectNone()} body={m.connectNoneBody()} icon="lock" />
    {:else}
      <form class="stack x-form" novalidate onsubmit={first} bind:this={element} aria-label={title}>
        {#if existing.length > 0}
          <div class="k-form-row">
            <Field id="{uid}-pick" label={m.connectPick()}>
              {#snippet control(at)}
                <select class="k-input" {...at} bind:value={picked}>
                  <option value="" disabled={!canCreate}>{canCreate ? m.connectNew() : m.connectChoose()}</option>
                  {#each existing as known (known.id)}<option value={known.id}>{known.name}</option>{/each}
                </select>
              {/snippet}
            </Field>
          </div>
        {/if}
        <More {list} label={m.dbMore()} />
        {#if making}
          <fieldset class="stack" disabled={create.isPending}>
            {#each ROWS as row (row[0])}
              <div class="k-form-row">
                {#each row as key (key)}
                  {@const text = FIELDS[key]}
                  {@render field(
                    key,
                    text.label(),
                    text.help(),
                    form[key],
                    (v) => {
                      form[key] = v;
                      problems = problems.filter((p) => p !== key);
                    },
                    problems.includes(key) ? text.need() : undefined,
                    key === "port",
                  )}
                {/each}
              </div>
            {/each}
          </fieldset>
          {#if nameTaken(create.error)}
            <p class="k-field-msg" role="alert">{m.nameTaken()}</p>
          {:else if create.isError}
            <ErrorState error={create.error} title={m.createFailed()} />
          {/if}
        {/if}
        <div class="row">
          <button class="k-btn k-btn--primary" disabled={create.isPending || (!making && picked === "")}>
            {create.isPending ? m.creating() : making ? m.create() : m.connectContinue()}
          </button>
        </div>
      </form>
    {/if}
  {:else}
    <Lazy load={registering} loading={Loading}>
      {#snippet children(RegisterDatabase)}<RegisterDatabase {ws} {chosen} {field} />{/snippet}
    </Lazy>
  {/if}
</div>

<style>
  .x-form {
    max-width: 44rem;
  }
  fieldset {
    border: 0;
    margin: 0;
    padding: 0;
    min-width: 0;
  }
</style>
