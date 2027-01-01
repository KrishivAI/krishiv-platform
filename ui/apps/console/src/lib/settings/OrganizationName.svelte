<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Renames the organization. Loaded when first opened. What is typed is based on the name as it was when the form
     opened: a change by someone else in the meantime is said beside the field. -->
<script lang="ts">
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { organizationQuery } from "#lib/frame/organization.ts";
  import * as org from "#lib/i18n/gen/orgsettings.ts";
  import * as m from "#lib/i18n/gen/settings-overview.ts";
  import { organizationNameProblem } from "#lib/org/model.ts";
  import NameDialog from "#lib/profile/NameDialog.svelte";
  import type { Naming } from "#lib/profile/names.ts";

  let { open = $bindable(false) }: { open?: boolean } = $props();

  const client = useQueryClient();
  const organization = createQuery(organizationQuery);
  let version = 0;
  $effect(() => {
    if (open) untrack(() => (version = organization.data?.version ?? 0));
  });

  /** The name was changed by someone else; the message is the field's. */
  class Stale extends Error {}
  const naming: Naming = {
    title: m.nameTitle(),
    current: () => organization.data?.name ?? "",
    autocomplete: "off",
    problem: organizationNameProblem,
    save: async (name) => {
      try {
        const set = body(await api.PATCH("/api/v1/org", { params: { header: ifMatch(version) }, body: { name } }));
        client.setQueryData(organizationQuery().queryKey, set);
      } catch (e) {
        if (!(e instanceof ApiError && e.status === 412)) throw e;
        const fresh = await organization.refetch();
        if (!fresh.data) throw e;
        version = fresh.data.version;
        if (fresh.data.name !== name) throw new Stale(org.stale({ value: fresh.data.name }));
      }
    },
    refused: (e) => {
      if (e instanceof Stale || (e instanceof ApiError && e.status === 400)) return e.message;
      return org.failed({ reason: e instanceof Error ? e.message : String(e) });
    },
  };
</script>

<NameDialog bind:open {naming} />
