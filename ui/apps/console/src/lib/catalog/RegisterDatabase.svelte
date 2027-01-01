<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Step 2 of "Register a database": tests the chosen connection and gives the database, or the outside catalog, its
     name here. Loaded when a connection is chosen. It ends on the database's own page. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick, type Snippet } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { addressOf, isCatalog, optionsOf, text } from "./connectors.ts";
  import { catalogNameOk, connectionQuery, nameTaken, schemaNames } from "./external.ts";
  import { catalogKeys as keys } from "./keys.ts";
  import { CONNECTION_TEST_SERVED } from "./served.ts";

  let {
    ws,
    chosen,
    field,
  }: {
    ws: string;
    /** The connection's id. */
    chosen: string;
    /** The page's own text field: id, label, help, value, setter, problem. */
    field: Snippet<[string, string, string, string, (v: string) => void, string | undefined]>;
  } = $props();

  const check = () => import("./ConnectionCheck.svelte");
  const client = useQueryClient();
  let element = $state<HTMLFormElement>();
  const focusFirst = async () => {
    await tick();
    element?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
  };

  const connection = createQuery(() => ({ ...connectionQuery(ws, chosen), retry: false }));
  let catalog = $state("");
  let database = $state<string>();
  let schemas = $state("");
  let badCatalog = $state(false);
  let badDatabase = $state(false);
  const databaseShown = $derived(database ?? connection.data?.options.database ?? "");

  /** An outside catalog has no database to name. */
  const lake = $derived(isCatalog(connection.data?.kind ?? ""));
  const registerLabel = $derived(lake ? m.registerCatalog() : m.registerDatabase());
  const warehouse = $derived(connection.data ? text(optionsOf(connection.data).warehouse) : "");

  const register = createMutation(() => ({
    mutationFn: async () => {
      const only = schemaNames(schemas);
      return body(
        await api.POST("/api/v1/w/{ws}/catalogs", {
          params: { path: { ws } },
          body: {
            name: catalog.trim(),
            kind: "foreign",
            connection: chosen,
            options: {
              ...(lake ? {} : { database: databaseShown.trim() }),
              ...(only.length > 0 ? { schemas: only } : {}),
            },
          },
        }),
      );
    },
    onSuccess: async (made: { name: string }) => {
      void client.invalidateQueries({ queryKey: keys.catalogs(ws) });
      await goto(resolve("/(app)/w/[ws]/catalog/__database/[...path]", { ws, path: encodeURIComponent(made.name) }));
    },
  }));
  async function second(e: SubmitEvent) {
    e.preventDefault();
    badCatalog = !catalogNameOk(catalog);
    badDatabase = !lake && databaseShown.trim() === "";
    if (badCatalog || badDatabase) await focusFirst();
    else register.mutate();
  }
</script>

{#if connection.isPending}
  <Loading lines={5} />
{:else if connection.isError}
  <ErrorState read error={connection.error} onRetry={() => connection.refetch()} />
{:else}
  <div class="stack k-measure">
    <p><strong>{connection.data.name}</strong></p>
    {#if lake}<p class="muted">{[addressOf(connection.data), warehouse].filter(Boolean).join(" · ")}</p>{/if}
    {#if CONNECTION_TEST_SERVED}{#key chosen}<Lazy load={check}>
          {#snippet children(ConnectionCheck)}<ConnectionCheck {ws} id={chosen} />{/snippet}
        </Lazy>{/key}{/if}
    <form class="stack" novalidate onsubmit={second} bind:this={element} aria-label={registerLabel}>
      <fieldset class="stack" disabled={register.isPending}>
        <div class="k-form-row">
          {@render field(
            "catalog",
            m.catalogName(),
            m.catalogNameHelp(),
            catalog,
            (v) => {
              catalog = v;
              badCatalog = false;
            },
            badCatalog ? m.needCatalog() : undefined,
          )}
          {#if !lake}
            {@render field(
              "db",
              m.fieldDatabase(),
              m.fieldDatabaseHelp(),
              databaseShown,
              (v) => {
                database = v;
                badDatabase = false;
              },
              badDatabase ? m.needDatabase() : undefined,
            )}
          {/if}
        </div>
        <div class="k-form-row">
          {@render field("schemas", m.schemas(), m.schemasHelp(), schemas, (v) => (schemas = v), undefined)}
        </div>
      </fieldset>
      {#if nameTaken(register.error)}
        <p class="k-field-msg" role="alert">{m.nameTaken()}</p>
      {:else if register.isError}
        <ErrorState error={register.error} title={lake ? m.registerCatalogFailed() : m.registerFailed()} />
      {/if}
      <div class="row">
        <button class="k-btn k-btn--primary" disabled={register.isPending}>
          {register.isPending ? m.registering() : registerLabel}
        </button>
      </div>
    </form>
  </div>
{/if}

<style>
  fieldset {
    border: 0;
    margin: 0;
    padding: 0;
    min-width: 0;
  }
</style>
