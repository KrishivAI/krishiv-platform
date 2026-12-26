<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- `/`: opens the workspace used last, else the first one the person may see; one that is still being created is
     waited for here, since none of its pages work yet. Signed out, the 401 goes to /login. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { ApiError, api, body } from "#lib/api/client.ts";
  import { productName } from "#lib/i18n/gen/frame.ts";
  import { workspacesShown } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/opening.ts";
  import { lastWorkspace } from "#lib/prefs.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const CREATING_POLL_MS = 3_000;

  type Workspace = Awaited<ReturnType<ReturnType<typeof workspacesQuery>["queryFn"]>>["items"][number];
  const preferred = (all: readonly Workspace[]) => all.find((w) => w.name === lastWorkspace()) ?? all[0];
  const ready = (all: readonly Workspace[]) => all.filter((w) => w.state !== "creating" && w.state !== "deleted");

  const workspaces = createQuery(() => ({
    ...workspacesQuery(),
    refetchInterval: ({ state }: { state: { data?: { items: Workspace[] } | undefined } }) => {
      const items = state.data?.items ?? [];
      return ready(items).length === 0 && items.some((w) => w.state === "creating") ? CREATING_POLL_MS : false;
    },
  }));
  const items = $derived(workspaces.data?.items);
  const target = $derived(items && preferred(ready(items)));
  const creating = $derived(items && !target ? preferred(items.filter((w) => w.state === "creating")) : undefined);
  const waiting = $derived(items !== undefined && !target);
  const me = createQuery(() => ({ ...meQuery(), enabled: waiting }));
  const admin = $derived(me.data?.organization_admin ?? false);

  $effect(() => {
    if (target) void goto(resolve("/(app)/w/[ws]", { ws: target.name }), { replaceState: true });
  });

  const again = createMutation(() => ({
    mutationFn: async (ws: string) =>
      body(await api.POST("/api/v1/org/workspaces/{ws}:retry", { params: { path: { ws } } })),
  }));
  const said = $derived.by(() => {
    if (again.isSuccess) return m.createAgainSent();
    if (!again.isError) return "";
    // A 409: the creation is still open, or it has just ended and the next read shows the workspace.
    if (again.error instanceof ApiError && again.error.status === 409) return m.createAgainRunning();
    return m.createAgainFailed({ reason: again.error.message });
  });
</script>

<svelte:head><title>{productName()}</title></svelte:head>
<main class="k-page" id="main">
  <h1 class="sr-only">{productName()}</h1>
  {#if creating}
    <Empty
      title={workspacesShown(workspaces) ? m.creatingTitle({ name: creating.name }) : m.creatingOnlyTitle()}
      body={admin ? `${m.creatingBody()} ${m.creatingStuck()}` : m.creatingBody()}
      icon="folder"
    >
      {#snippet actions()}
        {#if admin}
          <button class="k-btn" type="button" disabled={again.isPending} onclick={() => again.mutate(creating.id)}>
            {m.createAgain()}
          </button>
        {/if}
        <p role="status">{said}</p>
      {/snippet}
    </Empty>
  {:else if workspaces.isError}
    <ErrorState error={workspaces.error} onRetry={() => workspaces.refetch()} />
  {:else if waiting && me.isPending}
    <Loading stage={m.openingWorkspace()} />
  {:else if waiting}
    <Empty title={m.noWorkspaceTitle()} body={admin ? m.noWorkspaceAdminBody() : m.noWorkspaceBody()} icon="folder">
      {#snippet actions()}
        {#if admin}<a class="k-btn k-btn--primary" href={resolve("/(app)/org/workspaces")}>{m.openWorkspaces()}</a>{/if}
      {/snippet}
    </Empty>
  {:else}
    <Loading stage={m.openingWorkspace()} />
  {/if}
</main>
