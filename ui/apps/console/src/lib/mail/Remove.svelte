<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Asks before the mail server is removed, its password with it. It removes the version it was opened on; a newer one is
     taken only together with the warning that there is one. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, ifMatch } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/mail.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { type MailServer, mailQuery } from "./query.ts";

  let {
    open = $bindable(false),
    version = $bindable(),
    onremoved,
  }: { open?: boolean; /** None: it is gone already. */ version: number | undefined; onremoved: () => void } = $props();

  const client = useQueryClient();
  let stale = $state(false);
  const remove = createMutation(() => ({
    mutationFn: async (on: number) => {
      try {
        await api.DELETE("/api/v1/org/mail", { params: { header: ifMatch(on) } });
      } catch (error) {
        // Somebody else removed it: what was asked for is so.
        if (!(error instanceof ApiError && error.status === 404)) throw error;
      }
    },
    onMutate: () => (stale = false),
    onSuccess: async () => {
      await client.cancelQueries({ queryKey: mailQuery().queryKey });
      client.setQueryData(mailQuery().queryKey, null);
      open = false;
      onremoved();
    },
    onError: async (error: unknown) => {
      if (!(error instanceof ApiError && error.status === 412)) return;
      await client.invalidateQueries({ queryKey: mailQuery().queryKey });
      version = client.getQueryData<MailServer | null>(mailQuery().queryKey)?.version;
      stale = true;
    },
  }));
</script>

<FormDialog
  bind:open
  look="small"
  danger
  title={m.removeTitle()}
  action={m.remove()}
  busy={remove.isPending}
  onsubmit={() => {
    if (version !== undefined) return remove.mutate(version);
    open = false;
    onremoved();
  }}
  onclose={() => {
    stale = false;
    remove.reset();
  }}
>
  <p>{m.removeBody()}</p>
  {#snippet notice()}
    {#if stale}<div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{m.removeStale()}</div>
    {:else if remove.isError}<ErrorState error={remove.error} />{/if}
  {/snippet}
</FormDialog>
