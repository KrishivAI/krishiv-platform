<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- CLI sign-in, `/device` (device.html). `krishiv login` sends
     the person here with `?user_code=`, the server's `verification_uri_complete` (RFC 8628 section 3.3.1; `?code=` is read
     too); the code is only filled in, never approved on load. Signed out, the 401 comes back after sign-in. The request's host, address,
     place and time (GET /api/v1/me/device-requests/{user_code}) let a person spot someone else's code (RFC 8628
     section 5.4); Confirm (`:approve`) gives the waiting CLI its token, Deny (`:deny`) ends the request. A typed code
     accepts lower case and a missing dash. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import AuthHead from "#lib/auth/AuthHead.svelte";
  import FormError from "#lib/auth/FormError.svelte";
  import { normalizeUserCode } from "#lib/auth/device-code.ts";
  import * as auth from "#lib/i18n/gen/auth.ts";
  import * as m from "#lib/i18n/gen/device.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const fromLink = page.url.searchParams.get("user_code") || page.url.searchParams.get("code") || "";
  let code = $state(normalizeUserCode(fromLink));
  let typed = $state(fromLink);
  // Whether the code was typed here: one nobody asked for is then most likely a slip of the keys.
  let byHand = $state(false);

  const me = createQuery(meQuery);
  const request = createQuery(() => ({
    queryKey: keys.deviceRequest(code),
    queryFn: async () =>
      body(await api.GET("/api/v1/me/device-requests/{user_code}", { params: { path: { user_code: code } } })),
    enabled: code !== "",
    staleTime: 0,
  }));
  const failed = $derived(request.error instanceof ApiError ? request.error.status : undefined);
  const unknown = $derived(byHand && failed === 404);
  const expired = $derived(
    failed === 404 ||
      failed === 410 ||
      (request.data !== undefined && Date.parse(request.data.expires_at) <= Date.now()),
  );
  const when = $derived(
    request.data
      ? new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), timeStyle: "short" }).format(
          new Date(request.data.requested_at),
        )
      : "",
  );

  let outcome: "approved" | "denied" | undefined = $state();
  const decide = createMutation(() => ({
    mutationFn: async (verb: "approve" | "deny") => {
      const params = { params: { path: { user_code: code } } };
      if (verb === "approve") await api.POST("/api/v1/me/device-requests/{user_code}:approve", params);
      else await api.POST("/api/v1/me/device-requests/{user_code}:deny", params);
      return verb;
    },
    onSuccess: (verb: "approve" | "deny") => (outcome = verb === "approve" ? "approved" : "denied"),
  }));
  const decideExpired = $derived(decide.error instanceof ApiError && [404, 410].includes(decide.error.status));

  function lookUp(event: SubmitEvent) {
    event.preventDefault();
    byHand = true;
    const next = normalizeUserCode(typed);
    if (next === code) void request.refetch();
    else code = next;
  }

  function another() {
    decide.reset();
    byHand = true;
    code = typed = "";
  }
</script>

<svelte:head><title>{m.title()} · {frame.productName()}</title></svelte:head>
<AuthCard>
  {#if outcome === "approved"}
    <h1>{m.confirmedTitle()}</h1>
    <div class="k-callout k-callout--ok" role="status">
      <Icon name="check" />
      <p>{m.confirmedBody()}</p>
    </div>
  {:else if outcome === "denied"}
    <h1>{m.deniedTitle()}</h1>
    <p role="status">{m.deniedBody()}</p>
  {:else}
    <AuthHead title={m.title()} lead={me.data && m.signedInAs({ name: me.data.name })} />
    {#if !code || unknown}
      <form class="stack" onsubmit={lookUp}>
        <Field label={m.codeLabel()} id="code" error={unknown ? m.unknownCode() : undefined}>
          {#snippet control(at)}<input
              {...at}
              class="k-input mono"
              bind:value={typed}
              autocomplete="off"
              autocapitalize="characters"
              spellcheck="false"
              required
              {@attach (node) => {
                if (byHand) node.focus();
              }}
            />{/snippet}
        </Field>
        <button class="k-btn k-btn--primary">{auth.next()}</button>
      </form>
    {:else if request.isPending}
      <Loading stage={m.loading()} />
    {:else if expired || decideExpired}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <div>
          <strong>{m.expiredTitle()}</strong>
          <p>{m.expiredBody()}</p>
        </div>
      </div>
      <button class="k-btn" type="button" onclick={another}>{m.anotherCode()}</button>
    {:else if request.isError}
      <ErrorState error={request.error} onRetry={failed === 429 ? undefined : () => request.refetch()} />
    {:else}
      {@const r = request.data}
      <div class="k-field">
        <span class="k-label">{m.codeLabel()}</span>
        <code class="k-code auth-secret">{code}</code>
        <p class="help">{m.codeHelp()}</p>
      </div>
      <dl class="auth-asked">
        <div>
          <dt>{m.host()}</dt>
          <dd><bdi>{r.host}</bdi></dd>
        </div>
        <div>
          <dt>{m.address()}</dt>
          <dd><bdi>{r.address}</bdi></dd>
        </div>
        {#if r.place}
          <div>
            <dt>{m.place()}</dt>
            <dd><bdi>{r.place}</bdi></dd>
          </div>
        {/if}
        <div>
          <dt>{m.time()}</dt>
          <dd>{when}</dd>
        </div>
      </dl>
      <button
        class="k-btn k-btn--primary k-btn--lg"
        type="button"
        disabled={decide.isPending}
        onclick={() => decide.mutate("approve")}
      >
        {m.confirm()}
      </button>
      <button
        class="k-btn k-btn--danger"
        type="button"
        disabled={decide.isPending}
        onclick={() => decide.mutate("deny")}
      >
        {m.deny()}
      </button>
      {#if decide.isError}<FormError error={decide.error} />{/if}
    {/if}
  {/if}
  {#snippet foot()}<p>{m.denyNote()}</p>{/snippet}
</AuthCard>
