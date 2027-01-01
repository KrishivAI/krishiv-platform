<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Set up the source": the SQL that an admin of the source runs once before its changes can be copied (the role, its
     rights and the publication), and the check that it did what it should. The server writes the script from the names
     given here; nothing is sent to the source or kept. On a page that asks for the tables itself (`onPage`), the
     dialogs ask only for what that page does not. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/livechanges.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import CodePanel from "./CodePanel.svelte";
  import type { Connection } from "./external.ts";
  import { LIVE_CHANGES_SERVED } from "./served.ts";
  import { readTables } from "./slots.ts";
  import {
    checkRequest,
    checkSource,
    isOf,
    newAnswers,
    placed,
    publicationOk,
    refusedOf,
    verdict,
    type Checked,
    type CheckRequest,
  } from "./source-setup.ts";
  import SourceFields from "./SourceFields.svelte";
  import SourceFindings from "./SourceFindings.svelte";

  type ScriptRequest = components["schemas"]["CdcScriptRequest"];

  let {
    ws,
    connection,
    answers = $bindable(newAnswers()),
    checked = $bindable(),
    onPage,
  }: {
    ws: string;
    connection: Connection;
    answers?: ReturnType<typeof newAnswers>;
    /** The last check. */
    checked?: Checked | undefined;
    /** The page asks for the answers: shows what is wrong with them there, and says whether they can be sent. */
    onPage?: () => boolean;
  } = $props();

  const id = $props.id();
  let asked = $state(false);
  let role = $state("krishiv_cdc");
  let newRole = $state(true);
  const complete = $derived(!readTables(answers.tables).problem && publicationOk(answers));

  let writing = $state(false);
  const write = createMutation(() => ({
    mutationFn: async (request: ScriptRequest) => {
      const { script } = body(
        await api.POST("/api/v1/w/{ws}/connections/{con}:cdc-script", {
          params: { path: { ws, con: connection.id } },
          body: request,
        }),
      );
      // Only a role that the script makes has a place for its password there.
      return { script, password: request.new_role };
    },
    onSuccess: () => (writing = false),
  }));
  const scriptRequest = $derived<ScriptRequest>({
    role,
    ...checkRequest({ ...answers, unbounded: false }),
    new_role: newRole,
  });
  const scriptRefused = $derived(refusedOf(write.error, write.variables, scriptRequest));
  const spaced = $derived(role.trim() !== "" && role !== role.trim());

  let checking = $state(false);
  const leaving = new AbortController();
  $effect(() => () => leaving.abort());
  const check = createMutation(() => ({
    mutationFn: (request: CheckRequest) =>
      checkSource(ws, connection.id, request, leaving.signal, () => (checking = false)),
    onSuccess: (found, request) => (checked = { request, found }),
    onError: (error, request) => (checked = { request, error }),
  }));
  const request = $derived(checkRequest(answers));
  const checkRefused = $derived(refusedOf(checked?.error, checked?.request, request));
  const noRole = $derived(
    checked?.error instanceof ApiError && checked.error.errorClass === "KRISHIV_CDC_NO_REPLICATION_ROLE",
  );
  /** Asked only of a server that the check refused for it. It stays once it was accepted, so that it can be undone. */
  const noLimit = $derived(
    answers.unbounded ||
      checked?.request.allow_unbounded_wal === true ||
      checked?.found?.findings.some((f) => f.code === "wal_unbounded") === true,
  );
  /** On a page, an old check of other answers would be read as one of these. */
  const old = $derived(checked !== undefined && onPage !== undefined && !isOf(checked, answers));

  const found = $derived(check.isPending || old ? undefined : checked?.found);
  const said = $derived.by(() => {
    if (check.isPending) return checking ? "" : m.checking();
    if (old) return m.checkOld();
    if (found) return verdict(found);
    return checked && !checked.error ? m.checkSlow() : "";
  });

  function ask(what: "write" | "check") {
    asked = false;
    if (onPage && !onPage()) return;
    if (what === "write") writing = true;
    else if (onPage) check.mutate(request);
    else {
      // What an earlier check could not do is not about the one that is asked for now.
      if (checked?.error) checked = undefined;
      checking = true;
    }
  }
</script>

{#snippet failed()}
  {#if noRole}
    <div class="k-callout k-callout--err" role="alert">
      <div>
        <p>{m.noRole()}</p>
        <a href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]/edit", { ws, connection: connection.id })}>
          {m.noRoleEdit()}
        </a>
      </div>
    </div>
  {:else if checked?.error && Object.keys(placed(checked.error)).length === 0}
    <ErrorState error={checked.error} title={m.checkNot()} />
  {/if}
{/snippet}
{#snippet accept()}
  {#if noLimit}
    <label class="k-check"><input type="checkbox" bind:checked={answers.unbounded} />{m.unbounded()}</label>
  {/if}
{/snippet}
{#snippet reader()}
  <Field
    label={m.role()}
    help={m.roleHelp()}
    error={(asked && role.trim() === "" ? m.need() : undefined) ?? scriptRefused.role}
  >
    {#snippet control(at)}
      <input class="k-input" autocomplete="off" autocapitalize="none" spellcheck="false" {...at} bind:value={role} />
    {/snippet}
  </Field>
  {#if spaced}<p class="muted" role="status">{m.spaced()}</p>{/if}
  <label class="k-check"><input type="checkbox" bind:checked={newRole} />{m.newRole()}</label>
{/snippet}

<section class="k-part" aria-labelledby="{id}-setup">
  <div class={["k-part-head", { two: LIVE_CHANGES_SERVED }]}>
    <h2 id="{id}-setup">{m.setup()}</h2>
    <button class="k-btn k-btn--ghost" type="button" onclick={() => ask("write")}>{m.write()}</button>
    {#if LIVE_CHANGES_SERVED}
      <button class="k-btn k-btn--ghost" type="button" disabled={check.isPending} onclick={() => ask("check")}>
        {m.check()}
      </button>
    {/if}
  </div>
  <p>{m.setupBody()}</p>
  {#if write.data}
    <CodePanel title={m.script()} code={write.data.script} />
    <p class="muted">{write.data.password ? m.scriptNext() : m.scriptKept()}</p>
  {/if}
  {#if LIVE_CHANGES_SERVED}
    <p role="status" class:sr-only={said === "" || found}>{said}</p>
    {#if found}
      <SourceFindings check={found} />
    {/if}
    <!-- It is an answer too: a check before it was given is old then, and the box must not go with it. -->
    {#if onPage}{@render accept()}{/if}
    {#if !check.isPending && !checking && !old}{@render failed()}{/if}
  {/if}
</section>

<FormDialog
  bind:open={writing}
  title={m.writeTitle({ name: connection.name })}
  action={m.writeDo()}
  busy={write.isPending}
  onsubmit={() => {
    asked = true;
    if (complete && role.trim()) write.mutate(scriptRequest);
  }}
>
  {#if onPage}{@render reader()}{:else}
    <SourceFields bind:answers {asked} refused={scriptRefused}>{@render reader()}</SourceFields>
  {/if}
  {#snippet notice()}
    {#if write.isError && (onPage ? !scriptRefused.role : Object.keys(placed(write.error)).length === 0)}
      <ErrorState error={write.error} title={m.writeFailed()} />
    {/if}
  {/snippet}
</FormDialog>

{#if LIVE_CHANGES_SERVED && !onPage}
  <FormDialog
    bind:open={checking}
    title={m.checkTitle({ name: connection.name })}
    action={m.checkDo()}
    busy={check.isPending}
    onsubmit={() => {
      asked = true;
      if (complete) check.mutate(request);
    }}
  >
    <p>{m.checkHelp()}</p>
    <SourceFields bind:answers {asked} refused={checkRefused} />
    {@render accept()}
    {#snippet notice()}{@render failed()}{/snippet}
  </FormDialog>
{/if}

<style>
  .k-part-head {
    flex-wrap: wrap;
  }
  .k-part-head h2 {
    margin-right: auto;
  }
  @media (max-width: 767px) {
    .two h2 {
      flex-basis: 100%;
    }
    .two h2 + button {
      margin-left: -13px;
    }
  }
  .k-callout p {
    margin: 0;
  }
</style>
