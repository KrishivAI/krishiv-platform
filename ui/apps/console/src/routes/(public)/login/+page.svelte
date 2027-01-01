<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Sign in, `/login` (sign-in.html). The methods come from GET /api/v1/auth/methods:
     each identity provider (`oidc/{provider}:begin`, then the browser goes to the provider), email and password
     (`auth/password`, then the second step or the forced enrolment), a passkey (`passkey:begin|finish`). The
     provider's callback comes back with `?error=not_added` for a person nobody added: a page of its own that says whom to
     ask, never a person's name (the route is public) and never "invalid
     credentials". Where the company has a provider, that is the page's one main button and the password opens on
     request; without one the form stands there. Who resets a forgotten password stands under the password. Signed in, the page goes to `next` (nav.ts safeNext) or
     `/`. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- `next` is a checked path of this origin (safeNext) */
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import AuthHead from "#lib/auth/AuthHead.svelte";
  import AuthNotice from "#lib/auth/AuthNotice.svelte";
  import Enrol from "#lib/auth/Enrol.svelte";
  import FormError from "#lib/auth/FormError.svelte";
  import SecondStep from "#lib/auth/SecondStep.svelte";
  import type { Credential } from "#lib/auth/errors.ts";
  import { stageOf, type SignIn, type Stage } from "#lib/auth/flow.ts";
  import { httpsUrl, signWithPasskey } from "#lib/auth/ceremony.ts";
  import { passkeysAvailable } from "#lib/auth/webauthn.ts";
  import * as auth from "#lib/i18n/gen/auth.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/login.ts";
  import * as states from "#lib/i18n/gen/states.ts";
  import { openPath, safeNext } from "#lib/nav.ts";
  import { forgetSetupRedirects } from "#lib/prefs.ts";
  import { keys } from "#lib/query.ts";
  import Loading from "#lib/states/Loading.svelte";
  import SupportId from "#lib/states/SupportId.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  // Every session ends here (sign out, revoke all, a `401`): the next person in this tab gets their own first run.
  forgetSetupRedirects();

  const queryClient = useQueryClient();
  const methods = createQuery(() => ({
    queryKey: keys.authMethods(),
    queryFn: async () => body(await api.GET("/api/v1/auth/methods")),
  }));

  const next = $derived(safeNext(page.url.searchParams.get("next"), location.origin));
  const returned = $derived(page.url.searchParams.get("error"));
  // A restricted session that ended during enrolment, here (`ended`) or on another page (`?session=ended`).
  let ended = $state(false);
  const sessionEnded = $derived(ended || page.url.searchParams.get("session") === "ended");
  const session = $derived(page.url.searchParams.get("session"));
  // How the person came here, when it was not their own wish.
  const arrived = $derived.by(() => {
    if (sessionEnded) return { title: m.sessionEnded(), line: m.sessionEndedLine() };
    if (session === "reopen") return { title: m.sessionEndedLink(), line: m.sessionEndedLinkLine() };
    return session === "out" ? { title: m.signedOut(), line: m.signedOutLine() } : undefined;
  });
  const providers = $derived(methods.data?.oidc ?? []);
  const password = $derived(methods.data?.password === true);
  const passkey = $derived(methods.data?.passkey === true && passkeysAvailable());

  // The password's form: open where there is no provider, else once the person asked for it.
  let opened = $state(false);
  const typing = $derived(password && (opened || providers.length === 0));

  let stage: Stage | undefined = $state();
  let email = $state("");
  let secret = $state("");
  let busy = $state(false);
  let error: unknown = $state(undefined);
  let failedWith: Credential = $state("password");

  async function signedIn() {
    queryClient.clear(); // nothing from before sign-in is kept (TA5.5)
    await openPath(next ?? resolve("/"), (path) => goto(path, { replaceState: true }));
  }

  function onStep(step: SignIn) {
    const s = stageOf(step);
    if (s.kind === "signed_in") void signedIn();
    else stage = s;
  }

  async function run(credential: Credential, work: () => Promise<void>) {
    busy = true;
    error = undefined;
    try {
      await work();
    } catch (e) {
      failedWith = credential;
      error = e;
    } finally {
      busy = false;
    }
  }

  function withProvider(provider: string) {
    // `next` is not carried through the provider: `:begin` has no field for it.
    void run("provider", async () => {
      const answer = body(await api.POST("/api/v1/auth/oidc/{provider}:begin", { params: { path: { provider } } }));
      location.assign(httpsUrl(answer.authorization_url)); // the provider's own page
    });
  }

  function withPassword(event: SubmitEvent) {
    event.preventDefault();
    void run("password", async () => {
      const step = body(await api.POST("/api/v1/auth/password", { body: { email: email.trim(), password: secret } }));
      secret = ""; // not kept through the second step
      onStep(step);
    });
  }

  function withPasskey() {
    void run("passkey", async () => {
      onStep(await signWithPasskey());
    });
  }

  // The support id of the methods' failed call, shown with its copy button only when the answer carried one.
  const methodsSupportId = $derived(methods.error instanceof ApiError ? methods.error.supportId : undefined);
</script>

<svelte:head><title>{m.title()} · {frame.productName()}</title></svelte:head>
<AuthCard>
  {#if stage?.kind === "second_step"}
    <SecondStep {onStep} steps={stage.steps} />
  {:else if stage?.kind === "enrol"}
    <Enrol
      kind={password ? undefined : "passkey"}
      app={methods.data?.authenticator_app !== false}
      onDone={() => void signedIn()}
      onSessionEnded={() => {
        stage = undefined;
        ended = true;
      }}
    />
  {:else if stage?.kind === "unknown"}
    <AuthHead title={m.title()} />
    <AuthNotice title={auth.unknownStep()} line={auth.unknownStepLine()} />
  {:else if returned === "not_added"}
    <div role="alert"><AuthHead title={m.notAddedTitle()} lead={m.notAddedBody()} /></div>
    <p>{m.notAddedAsk()}</p>
    <a class="k-btn" href={resolve("/(public)/login")}>{m.anotherAccount()}</a>
  {:else if methods.isPending}
    <AuthHead title={m.title()} />
    <Loading stage={m.loading()} />
  {:else if methods.isError}
    <AuthHead title={m.title()} />
    <AuthNotice title={m.unavailable()} line={m.unavailableLine()}>
      {#if methodsSupportId}<SupportId id={methodsSupportId} />{/if}
      <div><button class="k-btn" type="button" onclick={() => methods.refetch()}>{states.retry()}</button></div>
    </AuthNotice>
  {:else}
    <AuthHead title={m.title()} />
    {#if arrived}<AuthNotice tone="warn" role="status" title={arrived.title} line={arrived.line} />{/if}
    {#if returned}<AuthNotice title={m.providerFailed()} line={m.providerFailedLine()} />{/if}
    <!-- Under the title, over what the person does next: it is about the try before. -->
    {#if error !== undefined}<FormError
        {error}
        credential={failedWith}
        invalid={failedWith === "password" ? { title: m.invalid() } : undefined}
      />{/if}
    {#if !typing}{@render withProviders()}{/if}
    {#if password && typing}
      <form class="stack" onsubmit={withPassword}>
        <Field label={auth.email()} id="email">
          {#snippet control(at)}
            <input
              {...at}
              class="k-input"
              type="email"
              autocomplete="username"
              bind:value={email}
              required
              {@attach (node) => {
                if (opened) node.focus();
              }}
            />
          {/snippet}
        </Field>
        <Field label={auth.password()} id="password" hint={m.forgot()}>
          {#snippet control(at)}<input
              {...at}
              class="k-input"
              type="password"
              autocomplete="current-password"
              bind:value={secret}
              required
            />{/snippet}
        </Field>
        <button class="k-btn k-btn--primary" disabled={busy}>{m.submit()}</button>
      </form>
    {/if}
    {#if passkey && (typing || !password)}
      <button class="k-btn" type="button" disabled={busy} onclick={withPasskey}>
        <Icon name="key" />{m.passkey()}
      </button>
    {/if}
    {#if typing}{@render withProviders()}
    {:else if password}
      <button class="k-btn" type="button" disabled={busy} onclick={() => (opened = true)}>
        {passkey ? m.usePasswordOrPasskey() : m.usePassword()}
      </button>
    {/if}
  {/if}
</AuthCard>

{#snippet withProviders()}
  {#each providers as p, i (p.id)}
    <button
      class={["k-btn", !typing && i === 0 && "k-btn--primary"]}
      type="button"
      disabled={busy}
      onclick={() => withProvider(p.id)}
    >
      {auth.provider({ provider: p.name })}
    </button>
  {/each}
{/snippet}
