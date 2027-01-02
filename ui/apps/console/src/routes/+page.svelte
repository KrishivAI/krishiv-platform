<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- `/`: opens the workspace used last, else the first one the person may see; one that is still being created is
     waited for here, since none of its pages work yet. Signed out, the 401 goes to /login. What the person sees
     meanwhile is in the card of the pages before sign-in: there is no workspace, so no frame, yet. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { ApiError, api, body } from "#lib/api/client.ts";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import AuthHead from "#lib/auth/AuthHead.svelte";
  import { productName } from "#lib/i18n/gen/frame.ts";
  import { workspacesShown } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/opening.ts";
  import { tellTabs } from "#lib/person.ts";
  import { lastWorkspace } from "#lib/prefs.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  // An identity provider leads here after its sign-in: a session began, and the other tabs have it too.
  tellTabs(null);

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
<AuthCard>
  {#if creating}
    <AuthHead
      title={workspacesShown(workspaces) ? m.creatingTitle({ name: creating.name }) : m.creatingOnlyTitle()}
      lead={m.creatingBody()}
    />
    {#if admin}
      <p class="muted">{m.creatingStuck()}</p>
      <button class="k-btn" type="button" disabled={again.isPending} onclick={() => again.mutate(creating.id)}>
        {m.createAgain()}
      </button>
      <p role="status">{said}</p>
    {/if}
  {:else if waiting && !me.isPending}
    <AuthHead title={m.noWorkspaceTitle()} lead={admin ? m.noWorkspaceAdminBody() : m.noWorkspaceBody()} />
    {#if admin}<a class="k-btn k-btn--primary" href={resolve("/(app)/org/workspaces")}>{m.openWorkspaces()}</a>{/if}
  {:else}
    <h1 class="sr-only">{productName()}</h1>
    {#if workspaces.isError}
      <ErrorState error={workspaces.error} onRetry={() => workspaces.refetch()} />
    {:else}
      <Loading stage={m.openingWorkspace()} />
    {/if}
  {/if}
</AuthCard>
