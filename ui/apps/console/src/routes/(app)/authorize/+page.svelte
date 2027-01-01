<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Consent for an MCP client, `/authorize`. `GET /api/v1/auth/authorize` sends the person here with the client's whole
     request in the query; signed out, the 401 comes back after sign-in. The page passes the request on unchanged: the
     server checks it again for both calls. GET /api/v1/me/client-consent says what is asked for, and nothing is decided on
     load. The answer (POST, Allow or Deny) names the client's address with the code or the refusal, and the browser
     goes there. The name is the client's own claim, so the page says that nobody verified it. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import AuthHead from "#lib/auth/AuthHead.svelte";
  import FormError from "#lib/auth/FormError.svelte";
  import { workspacesShown } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/authorize.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const FIELDS = [
    "response_type",
    "client_id",
    "redirect_uri",
    "code_challenge",
    "code_challenge_method",
    "resource",
    "state",
  ] as const;
  // Only the fields the address has: the server tells a missing one from an empty one.
  const request: Partial<Record<(typeof FIELDS)[number], string>> = {};
  for (const field of FIELDS) {
    const value = page.url.searchParams.get(field);
    if (value !== null) request[field] = value;
  }

  const me = createQuery(meQuery);
  // The only workspace has no name on any page. The answer waits for the list: where there are several, nobody allows a
  // client before they read which one it is for.
  const workspaces = createQuery(workspacesQuery);
  const named = $derived(workspacesShown(workspaces));
  const consent = createQuery(() => ({
    queryKey: keys.clientConsent(JSON.stringify(request)),
    queryFn: async () => body(await api.GET("/api/v1/me/client-consent", { params: { query: request } })),
    staleTime: 0,
  }));

  let outcome: "allowed" | "denied" | undefined = $state();
  const decide = createMutation(() => ({
    mutationFn: async (allow: boolean) => {
      const answer = body(await api.POST("/api/v1/me/client-consent", { body: { request, allow } }));
      return { allow, to: answer.redirect_to };
    },
    onSuccess: ({ allow, to }: { allow: boolean; to: string }) => {
      outcome = allow ? "allowed" : "denied";
      // `replace`: Back must not return to a request that has been answered.
      window.location.replace(to);
    },
  }));
</script>

<svelte:head><title>{m.title()} · {frame.productName()}</title></svelte:head>
<AuthCard>
  {#if outcome}
    <h1>{outcome === "allowed" ? m.allowedTitle() : m.deniedTitle()}</h1>
    <p role="status">{m.returning()}</p>
  {:else}
    <AuthHead title={m.title()} lead={me.data && m.signedInAs({ name: me.data.name })} />
    {#if consent.isPending || (consent.isSuccess && named === undefined)}
      <Loading stage={m.loading()} />
    {:else if consent.isError}
      <ErrorState error={consent.error} onRetry={() => consent.refetch()} />
    {:else}
      {@const asked = consent.data}
      <dl class="auth-asked">
        <div>
          <dt>{m.client()}</dt>
          <dd>
            <bdi>{asked.client_name}</bdi>
            <span class="k-badge k-badge--warn">{m.unverified()}</span>
            <p class="help">{m.unverifiedHelp()}</p>
          </dd>
        </div>
        {#if named}
          <div>
            <dt>{m.workspace()}</dt>
            <dd><bdi>{asked.workspace_name}</bdi></dd>
          </div>
        {/if}
        <div>
          <dt>{m.redirect()}</dt>
          <dd>
            <bdi class="mono">{asked.redirect_uri}</bdi>
            <p class="help">{m.redirectHelp()}</p>
          </dd>
        </div>
      </dl>
      <div>
        <p>{m.scope()}</p>
        <ul class="auth-list">
          <li>{m.scopeQuery()}</li>
          <li>{m.scopeLimit()}</li>
          <li>{m.scopeEnd()}</li>
        </ul>
      </div>
      <button
        class="k-btn k-btn--primary k-btn--lg"
        type="button"
        disabled={decide.isPending}
        onclick={() => decide.mutate(true)}
      >
        {m.allow()}
      </button>
      <button class="k-btn k-btn--lg" type="button" disabled={decide.isPending} onclick={() => decide.mutate(false)}>
        {m.deny()}
      </button>
      {#if decide.isError}<FormError error={decide.error} />{/if}
    {/if}
  {/if}
  {#snippet foot()}<p>{m.denyNote()}</p>{/snippet}
</AuthCard>
