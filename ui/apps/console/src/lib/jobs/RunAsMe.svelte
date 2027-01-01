<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Asks before a job that runs as someone else is saved to run as the person who saves it. -->
<script lang="ts">
  import { useQueryClient } from "@tanstack/svelte-query";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/jobs-run-as.ts";
  import { samePerson } from "#lib/person.ts";
  import { meQuery } from "#lib/session.ts";

  let {
    open = $bindable(),
    who,
    busy,
    onconfirm,
  }: {
    open: boolean;
    /** Whom it runs as now. */
    who: string;
    busy: boolean;
    /** `me` reads who that is, and fails when it is no longer the person who was asked. */
    onconfirm: (me: () => Promise<string>) => void;
  } = $props();

  const client = useQueryClient();
  const same = samePerson();
  async function me() {
    const { id } = await client.fetchQuery(meQuery());
    await same();
    return id;
  }
</script>

<Confirm bind:open title={m.title()} action={m.action()} {busy} onconfirm={() => onconfirm(me)}>
  <p>{m.body({ who })}</p>
</Confirm>
