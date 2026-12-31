<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Sign in, `/login` (sign-in.html). The methods come from GET /api/v1/auth/methods:
     each identity provider (`oidc/{provider}:begin`, then the browser goes to the provider), email and password
     (`auth/password`, then the second step or the forced enrolment), a passkey (`passkey:begin|finish`). The
     provider's callback comes back with `?error=not_added` for a person nobody added: "ask your organization's
     administrator", never a person's name (the route is public) and never "invalid
     credentials". Who resets a forgotten password stands under the password. Signed in, the page goes to `next` (nav.ts safeNext) or
     `/`. Before the install is set up (`setup_needed`) nobody can sign in: the page says so and how to go on, without
     a form. At another address than the console's own no passkey is offered (address.ts). A reload at the second step
     starts over, and says that. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- `next` is a checked path of this origin (safeNext) */
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import { atOwnAddress } from "#lib/auth/address.ts";
  import Enrol from "#lib/auth/Enrol.svelte";
  import FormError from "#lib/auth/FormError.svelte";
  import SecondStep from "#lib/auth/SecondStep.svelte";
  import type { Credential } from "#lib/auth/errors.ts";
  import { stageOf, type SignIn, type Stage } from "#lib/auth/flow.ts";
  import { httpsUrl, signWithPasskey } from "#lib/auth/ceremony.ts";
  import { passkeysAvailable } from "#lib/auth/webauthn.ts";
  import WrongAddress from "#lib/auth/WrongAddress.svelte";
  import * as auth from "#lib/i18n/gen/auth.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/login.ts";
  import * as states from "#lib/i18n/gen/states.ts";
  import { openPath, safeNext } from "#lib/nav.ts";
  import { forgetSetupRedirects, rememberSignInOpen, takeSignInOpen } from "#lib/prefs.ts";
  import { keys } from "#lib/query.ts";
  import Loading from "#lib/states/Loading.svelte";
  import SupportId from "#lib/states/SupportId.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  // Every session ends here (sign out, revoke all, a `401`): the next person in this tab gets their own first run.
  forgetSetupRedirects();
  const restarted = takeSignInOpen();
  // Left by a link, not reloaded: the next visit has nothing to explain.
  $effect(() => () => rememberSignInOpen(false));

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
  const reopenLink = $derived(!ended && page.url.searchParams.get("session") === "reopen");
  const providers = $derived(methods.data?.oidc ?? []);
  const password = $derived(methods.data?.password === true);
  const elsewhere = $derived(
    methods.data?.passkey === true
      ? atOwnAddress(methods.data.console_url, page.url.pathname + page.url.search)
      : undefined,
  );
  const passkey = $derived(methods.data?.passkey === true && !elsewhere && passkeysAvailable());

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
    rememberSignInOpen(s.kind === "second_step");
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
    <SecondStep {onStep} steps={stage.steps} consoleUrl={methods.data?.console_url} />
  {:else if stage?.kind === "enrol"}
    <Enrol
      kind={password ? undefined : "passkey"}
      app={methods.data?.authenticator_app !== false}
      consoleUrl={methods.data?.console_url}
      onDone={() => void signedIn()}
      onSessionEnded={() => {
        stage = undefined;
        ended = true;
      }}
    />
  {:else if stage?.kind === "unknown"}
    <h1>{m.title()}</h1>
    <p role="alert">{auth.unknownStep()}</p>
  {:else if methods.isPending}
    <h1>{m.title()}</h1>
    <Loading stage={m.loading()} />
  {:else if methods.isError}
    <h1>{m.title()}</h1>
    <div class="k-callout k-callout--err" role="alert">
      <Icon name="err" />
      <div class="stack">
        <p>{m.unavailable()}</p>
        {#if methodsSupportId}<SupportId id={methodsSupportId} />{/if}
        <div><button class="k-btn" type="button" onclick={() => methods.refetch()}>{states.retry()}</button></div>
      </div>
    </div>
  {:else if methods.data.setup_needed}
    <h1>{m.setupTitle()}</h1>
    <p>{m.setupBody()}</p>
  {:else}
    <h1>{m.title()}</h1>
    {#if sessionEnded || reopenLink}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <p>{reopenLink ? m.sessionEndedLink() : m.sessionEnded()}</p>
      </div>
    {:else if restarted}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <p>{m.restarted()}</p>
      </div>
    {/if}
    {#if returned === "not_added"}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <div>
          <strong>{m.notAddedTitle()}</strong>
          <p>{m.notAddedBody()}</p>
        </div>
      </div>
    {:else if returned}
      <div class="k-callout k-callout--err" role="alert">
        <Icon name="err" />
        <p>{m.providerFailed()}</p>
      </div>
    {/if}
    {#each providers as p, i (p.id)}
      <button
        class={["k-btn", "k-btn--lg", i === 0 && "k-btn--primary"]}
        type="button"
        disabled={busy}
        onclick={() => withProvider(p.id)}
      >
        <Icon name="key" />{auth.provider({ provider: p.name })}
      </button>
    {/each}
    {#if providers.length && (password || passkey)}<div class="auth-or">{m.or()}</div>{/if}
    {#if password}
      <form class="stack" onsubmit={withPassword}>
        <Field label={auth.email()} id="email">
          {#snippet control(at)}
            <input {...at} class="k-input" type="email" autocomplete="username" bind:value={email} required />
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
        <button class={["k-btn", !providers.length && "k-btn--primary"]} disabled={busy}>{m.submit()}</button>
      </form>
    {/if}
    {#if passkey}
      <button class="k-btn k-btn--ghost" type="button" disabled={busy} onclick={withPasskey}>
        <Icon name="lock" />{m.passkey()}
      </button>
    {/if}
    {#if elsewhere}<WrongAddress href={elsewhere} />{/if}
    {#if error !== undefined}<FormError
        {error}
        credential={failedWith}
        invalid={failedWith === "password" ? m.invalid() : undefined}
        onlyWay={!password && !providers.length}
      />{/if}
  {/if}
</AuthCard>
