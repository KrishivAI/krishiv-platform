<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The workspaces where a service principal holds a role, each with a link to the Access page where the role is
     changed. Grants on single objects have no route by grantee, so the text says where they are. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/serviceprincipals.ts";
  import { roleWord } from "#lib/access/model.ts";
  import { servicePrincipalRolesQuery } from "#lib/serviceprincipals/roles.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const several = $derived(severalWorkspaces() === true);

  let { id, name }: { id: string; name: string } = $props();
  const roles = createQuery(() => servicePrincipalRolesQuery(id));
  const uid = $props.id();
</script>

<section class="p-section" aria-labelledby="{uid}-a">
  <div class="t-head"><h2 id="{uid}-a">{m.access()}</h2></div>
  {#if roles.data}
    {#if roles.data.length > 0}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.accessLabel({ name })}>
        <table class="k-grid">
          <thead>
            <tr>
              {#if several}<th scope="col">{m.accessWorkspace()}</th>{/if}<th scope="col">{m.accessRole()}</th>
            </tr>
          </thead>
          <tbody>
            {#each roles.data as r (r.workspace.id)}
              {@const to = resolve("/(app)/w/[ws]/access", { ws: r.workspace.name })}
              {@const held = r.roles.map(roleWord).join(", ")}
              <tr>
                {#if several}<td><a href={to}>{r.workspace.name}</a></td>{/if}
                <td>
                  {#if several}{held}{:else}<a href={to}>{held}</a>{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <p class="sub">{m.accessNote()}</p>
    {:else}
      <p class="sub">{m.accessNone()}</p>
    {/if}
  {:else if roles.isError}
    <ErrorState error={roles.error} onRetry={() => roles.refetch()} />
  {:else}
    <Loading lines={2} />
  {/if}
</section>
