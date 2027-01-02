<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Save the query": its title, from which the name other documents use is made. Loaded when it is first opened. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError, workspaceIds } from "#lib/api/client.ts";
  import { NotKnown, pinnedTo } from "#lib/computes/saving.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { whileOpen } from "./closed.ts";
  import { createSavedQuery, titleOf, type CreateKeys, type Like } from "./saved-query.ts";

  let {
    ws,
    sql,
    title,
    like,
    onclose,
    onsaved,
  }: {
    ws: string;
    sql: string;
    /** What the name field starts with. */
    title: string;
    /** What the new query declares besides its text and title. */
    like?: Like;
    /** `sending`: a request is on its way, so an answer may still come. */
    onclose: (sending: boolean) => void;
    /** `at`: what an address calls the workspace it was saved in: the name, or the id once another one has the name. */
    onsaved: (query: { id: string; name: string }, title: string, at: string) => void | Promise<void>;
  } = $props();

  const client = useQueryClient();
  // svelte-ignore state_referenced_locally
  let typed = $state(title);
  let wrong = $state("");

  const keys: CreateKeys = new Map();
  let open = $state(true);
  // The workspace the window was opened in: the query goes there, also when another one has the name by the save.
  // svelte-ignore state_referenced_locally
  const idIn = pinnedTo(ws);

  /** As it was when it was sent: the answer may come after this window has gone. */
  type Sent = { ws: string; name: string; sql: string; like?: Like; onsaved: typeof onsaved };
  const save = createMutation(() => ({
    mutationFn: async (sent: Sent) => {
      // Before the look-up: whoever signs in during it is not the one who pressed Save.
      const mine = whileOpen(() => open);
      return createSavedQuery(await idIn(sent.ws), sent.name, sent.sql, keys, sent.like, mine);
    },
    onSuccess: async (q: Awaited<ReturnType<typeof createSavedQuery>>, sent: Sent) => {
      void client.invalidateQueries({ queryKey: ["w", sent.ws, "saved-query"] });
      const id = await idIn(sent.ws);
      // By its id as well when it cannot be learnt whose the name is now.
      const now = await workspaceIds.idOf(sent.ws).catch(() => undefined);
      void sent.onsaved(q, titleOf(q), now === id ? sent.ws : id);
    },
  }));
  const refused = $derived.by(() => {
    if (!save.isError) return "";
    const e = save.error;
    if (e instanceof NotKnown) return m.saveWhere();
    if (!(e instanceof ApiError)) return m.saveFailed();
    if (e.status === 403) return m.adminOnly();
    if (e.errorClass === "KRISHIV_OBJECT_NAME_TAKEN") return m.namesTaken();
    return e.body?.message ?? m.saveFailed();
  });

  function submit() {
    const name = typed.trim();
    wrong = name === "" ? m.nameNeeded() : [...name].length > 128 ? m.nameLong() : "";
    if (!wrong) save.mutate({ ws, name, sql, like, onsaved });
  }
</script>

<FormDialog
  bind:open
  title={m.saveTitle()}
  action={save.isPending ? m.saving() : m.save()}
  busy={save.isPending}
  onsubmit={submit}
  onclose={() => onclose(save.isPending)}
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
