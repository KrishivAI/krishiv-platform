<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The SQL that an admin of the source runs once before its changes can be copied: the role, its rights and the
     publication. The server writes it from the names given here; nothing is sent to the source or kept. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/livechanges.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import CodePanel from "./CodePanel.svelte";
  import { serverProblems } from "./connection-values.ts";
  import type { Connection } from "./external.ts";
  import { readTables } from "./slots.ts";

  type Request = components["schemas"]["CdcScriptRequest"];

  let { ws, connection }: { ws: string; connection: Connection } = $props();

  const id = $props.id();
  let open = $state(false);
  let asked = $state(false);
  // Kept between two scripts: the second one usually changes one answer.
  let tables = $state("");
  let role = $state("krishiv_cdc");
  let newRole = $state(true);
  let publicationName = $state("krishiv");
  let publication = $state<NonNullable<Request["publication"]>>("provided");
  let service = $state<NonNullable<Request["service"]>>("self_managed");

  const read = $derived(readTables(tables));
  const write = createMutation(() => ({
    mutationFn: async (request: Request) => {
      const { script } = body(
        await api.POST("/api/v1/w/{ws}/connections/{con}:cdc-script", {
          params: { path: { ws, con: connection.id } },
          body: request,
        }),
      );
      // Only a role that the script makes has a place for its password there.
      return { script, password: request.new_role };
    },
    onSuccess: () => (open = false),
  }));
  // The names go as typed: PostgreSQL takes a space at either end, and without it the name is another one.
  const request = $derived<Request>({
    role,
    publication_name: publicationName,
    tables: read.tables,
    publication,
    service,
    new_role: newRole,
  });
  /** What the server said of a field, until that field is changed. */
  const refused = $derived.by(() => {
    const sent = write.variables;
    if (!sent) return {};
    const found = serverProblems(write.error, { role: "", publication_name: "", tables: "" });
    const same = (key: string) =>
      JSON.stringify(sent[key as keyof Request]) === JSON.stringify(request[key as keyof Request]);
    return Object.fromEntries(Object.entries(found).filter(([key]) => same(key)));
  });
  const unplaced = $derived(
    write.isError &&
      Object.keys(serverProblems(write.error, { role: "", publication_name: "", tables: "" })).length === 0,
  );
  const spaced = (value: string) => value.trim() !== "" && value !== value.trim();
  const needed = (value: string) => (asked && value.trim() === "" ? m.need() : undefined);

  function submit() {
    asked = true;
    if (!read.problem && role.trim() && publicationName.trim()) write.mutate(request);
  }
</script>

<section class="k-part" aria-labelledby="{id}-setup">
  <div class="k-part-head">
    <h2 id="{id}-setup">{m.setup()}</h2>
    <button
      class="k-btn k-btn--ghost"
      type="button"
      onclick={() => {
        asked = false;
        open = true;
      }}
    >
      {m.write()}
    </button>
  </div>
  <p>{m.setupBody()}</p>
  {#if write.data}
    <CodePanel title={m.script()} code={write.data.script} />
    <p class="muted">{write.data.password ? m.scriptNext() : m.scriptKept()}</p>
  {/if}
</section>

<FormDialog
  bind:open
  title={m.writeTitle({ name: connection.name })}
  action={m.writeDo()}
  busy={write.isPending}
  onsubmit={submit}
>
  <Field label={m.tables()} help={m.tablesHelp()} error={(asked ? read.problem : undefined) ?? refused.tables}>
    {#snippet control(at)}
      <textarea class="k-textarea mono" rows="4" autocapitalize="none" spellcheck="false" {...at} bind:value={tables}
      ></textarea>
    {/snippet}
  </Field>
  <Field label={m.role()} help={m.roleHelp()} error={needed(role) ?? refused.role}>
    {#snippet control(at)}
      <input class="k-input" autocomplete="off" autocapitalize="none" spellcheck="false" {...at} bind:value={role} />
    {/snippet}
  </Field>
  {#if spaced(role)}<p class="muted" role="status">{m.spaced()}</p>{/if}
  <label class="k-check"><input type="checkbox" bind:checked={newRole} />{m.newRole()}</label>
  <Field label={m.publication()} error={needed(publicationName) ?? refused.publication_name}>
    {#snippet control(at)}
      <input
        class="k-input"
        autocomplete="off"
        autocapitalize="none"
        spellcheck="false"
        {...at}
        bind:value={publicationName}
      />
    {/snippet}
  </Field>
  {#if spaced(publicationName)}<p class="muted" role="status">{m.spaced()}</p>{/if}
  <Radios
    label={m.owner()}
    options={[
      { value: "provided", label: m.ownerAdmin(), line: m.ownerAdminLine() },
      { value: "managed", label: m.ownerOurs(), line: m.ownerOursLine() },
    ]}
    bind:value={publication}
  />
  <Field label={m.service()}>
    {#snippet control(at)}
      <select class="k-select" {...at} bind:value={service}>
        <option value="self_managed">{m.serviceSelf()}</option>
        <option value="amazon_rds">{m.serviceRds()}</option>
        <option value="other">{m.serviceOther()}</option>
      </select>
    {/snippet}
  </Field>
  {#snippet notice()}
    {#if unplaced}<ErrorState error={write.error} title={m.writeFailed()} />{/if}
  {/snippet}
</FormDialog>
