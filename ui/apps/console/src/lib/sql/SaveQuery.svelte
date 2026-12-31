<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Save the query": its title, from which the name other documents use is made. Loaded when it is first opened. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { createSavedQuery, titleOf } from "./saved-query.ts";

  let {
    ws,
    sql,
    title,
    onclose,
    onsaved,
  }: {
    ws: string;
    sql: string;
    /** What the name field starts with. */
    title: string;
    onclose: () => void;
    /** The new query's name. */
    onsaved: (name: string, title: string) => void;
  } = $props();

  const client = useQueryClient();
  // svelte-ignore state_referenced_locally
  let typed = $state(title);
  let wrong = $state("");

  const save = createMutation(() => ({
    mutationFn: (name: string) => createSavedQuery(ws, name, sql),
    onSuccess: (q: Awaited<ReturnType<typeof createSavedQuery>>) => {
      void client.invalidateQueries({ queryKey: ["w", ws, "saved-query"] });
      onsaved(q.name, titleOf(q));
    },
  }));
  const refused = $derived.by(() => {
    if (!save.isError) return "";
    const e = save.error;
    if (!(e instanceof ApiError)) return m.saveFailed();
    if (e.status === 403) return m.adminOnly();
    if (e.code === "KRISHIV_OBJECT_NAME_TAKEN") return m.namesTaken();
    return e.body?.message ?? m.saveFailed();
  });

  function submit() {
    const name = typed.trim();
    wrong = name === "" ? m.nameNeeded() : [...name].length > 128 ? m.nameLong() : "";
    if (!wrong) save.mutate(name);
  }
</script>

<FormDialog
  open
  title={m.saveTitle()}
  action={save.isPending ? m.saving() : m.save()}
  busy={save.isPending}
  onsubmit={submit}
  {onclose}
  notice={refused ? notice : undefined}
>
  <Field label={m.name()} error={wrong}>
    {#snippet control(at)}
      <input class="k-input" {...at} bind:value={typed} readonly={save.isPending} autocomplete="off" />
    {/snippet}
  </Field>
</FormDialog>

{#snippet notice()}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />
    <p>{refused}</p>
  </div>
{/snippet}
