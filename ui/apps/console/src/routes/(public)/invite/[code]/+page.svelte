<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Accept an invitation, `/invite/{code}` (invite.html). GET
     /api/v1/auth/invitations/{code} says who invited which address, to which organization, until when, and what
     `:accept` takes (`methods`): under `password_and_second_step` a new password, then the forced second step;
     under `passkey_only` `{}`, then a passkey is enrolled; under `oidc_only` `{}`, and the answer is the
     provider's `authorization_url`. An unknown, used and expired code answer the same `404`, one state, so the
     page never tells a guesser which codes were real. The address is masked until the invitation is accepted; the answer
     has it whole, and the next page says it. A passkey needs the console's own address (address.ts), said before
     anything is accepted. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { atOwnAddress } from "#lib/auth/address.ts";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import AuthHead from "#lib/auth/AuthHead.svelte";
  import { onlySpaces, tooLong, tooShort } from "#lib/auth/password.ts";
  import Enrol from "#lib/auth/Enrol.svelte";
  import FormError from "#lib/auth/FormError.svelte";
  import SecondStep from "#lib/auth/SecondStep.svelte";
  import { httpsUrl } from "#lib/auth/ceremony.ts";
  import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "#lib/auth/served.ts";
  import { passkeysAvailable } from "#lib/auth/webauthn.ts";
  import WrongAddress from "#lib/auth/WrongAddress.svelte";
  import { stageOf, type SignIn, type Stage } from "#lib/auth/flow.ts";
  import { forgetSetupRedirects } from "#lib/prefs.ts";
  import * as auth from "#lib/i18n/gen/auth.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/invite.ts";
  import * as profile from "#lib/i18n/gen/profile.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { sessionEndedHref } from "#lib/nav.ts";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const code = $derived(page.params.code ?? "");
  const queryClient = useQueryClient();
  const invitation = createQuery(() => ({
    queryKey: keys.invitation(code),
    queryFn: async () => body(await api.GET("/api/v1/auth/invitations/{code}", { params: { path: { code } } })),
  }));
  // Only for the console's own address: what `:accept` takes is the invitation's.
  const methods = createQuery(() => ({
    queryKey: keys.authMethods(),
    queryFn: async () => body(await api.GET("/api/v1/auth/methods")),
  }));
  const consoleUrl = $derived(methods.data?.console_url);
  const elsewhere = $derived(atOwnAddress(consoleUrl, page.url.pathname));
  const notFound = $derived(invitation.error instanceof ApiError && invitation.error.status === 404);
  const inv = $derived(invitation.data);
  // What `:accept` takes: a password when the policy has one, else the provider, else a passkey.
  const mode = $derived.by(() => {
    const methods = inv?.methods;
    if (!methods) return undefined;
    if (methods.password) return "password" as const;
    if (methods.oidc.length) return "oidc" as const;
    return methods.passkey ? ("passkey" as const) : undefined;
  });
  const provider = $derived(inv?.methods.oidc[0]?.name);
  // The second step after a password, or the passkey itself, needs a browser with passkeys unless an app will do.
  const noPasskey = $derived(
    (elsewhere !== undefined || !passkeysAvailable()) &&
      (mode === "passkey" || (mode === "password" && !(AUTHENTICATOR_APP_SERVED && inv?.methods.authenticator_app))),
  );
  // A reset of someone's sign-in uses the same link and is never worded as "you were added".
  const reset = $derived(inv?.purpose === "reset");
  // Someone new who sets a password goes through three pages, as in setup: the account, the second step, the codes.
  const numbered = $derived(mode === "password" && !reset);
  // A reset of the second step only: the password stays, and the page asks for the one the person has.
  const keeps = $derived(inv?.keeps_password === true);
  const until = $derived(
    inv?.expires_at
      ? new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }).format(
          new Date(inv.expires_at),
        )
      : undefined,
  );

  let password = $state("");
  let tried = $state(false);
  let busy = $state(false);
  let error: unknown = $state(undefined);
  let stage: Stage | undefined = $state();
  let timedOut = $state(false);
  // The whole address, once `:accept` answered it.
  let email: string | undefined = $state();
  // The password's own sentence, checked before the call (the server refuses one over its byte limit with a `400`
  // that the invitation's "did not work" sentence would misname).
  const passwordMsg = $derived.by(() => {
    if (!tried || keeps) return undefined;
    if (tooShort(password)) return auth.passwordShort();
    if (onlySpaces(password)) return auth.passwordBlank();
    return tooLong(password) ? auth.passwordLong() : undefined;
  });

  function signedIn() {
    forgetSetupRedirects(); // someone else may have used this browser: their first run is not this person's
    queryClient.clear();
    void goto(resolve("/"), { replaceState: true });
  }

  function onStep(step: SignIn) {
    const s = stageOf(step);
    if (s.kind === "signed_in") signedIn();
    else stage = s;
  }

  async function run(work: () => Promise<void>) {
    busy = true;
    error = undefined;
    try {
      await work();
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }

  async function accept(payload: { password?: string }) {
    const answer = body(
      await api.POST("/api/v1/auth/invitations/{code}:accept", { params: { path: { code } }, body: payload }),
    );
    email = answer.email;
    if (answer.authorization_url !== undefined) location.assign(httpsUrl(answer.authorization_url));
    else if (answer.state !== undefined) onStep({ state: answer.state });
    else stage = { kind: "unknown" };
  }

  function withoutPassword() {
    timedOut = false;
    void run(() => accept({}));
  }

  function withPassword(event: SubmitEvent) {
    event.preventDefault();
    tried = true;
    if (!keeps && (tooShort(password) || onlySpaces(password) || tooLong(password))) return;
    void run(async () => {
      await accept({ password });
      password = "";
    });
  }

  // The restricted session ended before a second step was added. Under `passkey_only` the code stays redeemable until
  // a passkey is registered: back to the invitation's own button, one more `:accept`. With a password the code is
  // used up and rule 1's window covers the sign-in: sign in again, into the same stage.
  function sessionEnded() {
    if (mode === "passkey") {
      stage = undefined;
      timedOut = true;
    } else signInAgain();
  }

  function signInAgain() {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- sessionEndedHref resolves the login path
    void goto(sessionEndedHref("/"), { replaceState: true });
  }
</script>

<svelte:head><title>{m.titleNoOrg()} · {frame.productName()}</title></svelte:head>
<AuthCard>
  {#if stage?.kind === "enrol"}
    <Enrol
      kind={mode === "passkey" ? "passkey" : undefined}
      app={inv?.methods.authenticator_app}
      steps={numbered}
      {consoleUrl}
      {email}
      onDone={signedIn}
      onSessionEnded={sessionEnded}
    />
  {:else if stage?.kind === "second_step"}
    <SecondStep {onStep} steps={stage.steps} {consoleUrl} />
  {:else if stage?.kind === "unknown"}
    <h1>{m.titleNoOrg()}</h1>
    <p role="alert">{auth.unknownStep()}</p>
  {:else if invitation.isPending || methods.isPending}
    <h1>{m.titleNoOrg()}</h1>
    <Loading stage={m.loading()} />
  {:else if notFound}
    <h1>{m.notFoundTitle()}</h1>
    <p>{m.notFoundBody()}</p>
  {:else if invitation.isError}
    <h1>{m.titleNoOrg()}</h1>
    <ErrorState error={invitation.error} onRetry={() => invitation.refetch()} />
  {:else if inv && mode}
    <AuthHead
      title={reset ? m.resetTitle() : m.title({ organization: inv.organization })}
      step={numbered ? (RECOVERY_CODES_SERVED ? auth.stepAccount() : auth.stepAccountOfTwo()) : undefined}
    >
      <p class="muted">
        {reset ? m.resetBy({ inviter: inv.inviter, organization: inv.organization }) : m.by({ inviter: inv.inviter })}
        {#if until}{reset ? m.resetUntil({ date: until }) : m.until({ date: until })}{/if}
      </p>
    </AuthHead>
    {#if mode === "oidc"}
      <button class="k-btn k-btn--primary k-btn--lg" type="button" disabled={busy} onclick={withoutPassword}>
        <Icon name="key" />{provider ? auth.provider({ provider }) : m.submitProvider()}
      </button>
    {:else if noPasskey && elsewhere}
      <WrongAddress href={elsewhere} />
    {:else if noPasskey}
      <!-- Said before anything is accepted: the link still works in a browser that can add a passkey. -->
      <div class="k-callout k-callout--err" role="alert">
        <Icon name="err" />
        <p>{mode === "passkey" ? auth.passkeyNeeded() : auth.passkeyRequired()}</p>
      </div>
    {:else if mode === "passkey"}
      <button class="k-btn k-btn--primary k-btn--lg" type="button" disabled={busy} onclick={withoutPassword}>
        <Icon name="lock" />{m.submitPasskey()}
      </button>
    {:else}
      {#if elsewhere}<WrongAddress href={elsewhere} />{/if}
      <form class="stack" onsubmit={withPassword}>
        <Field label={auth.email()} id="email" help={m.emailHelp({ inviter: inv.inviter })}>
          {#snippet control(at)}
            <!-- Masked, so not a user name for a password manager to save. -->
            <input {...at} class="k-input" type="email" autocomplete="off" value={inv.email} readonly />
          {/snippet}
        </Field>
        <Field
          label={keeps ? profile.passwordCurrent() : auth.newPassword()}
          id="password"
          help={keeps ? undefined : auth.passwordHelp()}
          error={passwordMsg}
        >
          {#snippet control(at)}
            <input
              {...at}
              class="k-input"
              type="password"
              autocomplete={keeps ? "current-password" : "new-password"}
              bind:value={password}
              required
            />
          {/snippet}
        </Field>
        <button class="k-btn k-btn--primary" disabled={busy}>{m.submit()}</button>
      </form>
    {/if}
    {#if timedOut}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <p>{m.timedOut()}</p>
      </div>
    {/if}
    {#if error !== undefined}<FormError {error} invalid={m.invalid()} taken={m.taken()} />{/if}
  {:else}
    <h1>{m.titleNoOrg()}</h1>
    <p role="alert">{auth.unknownStep()}</p>
  {/if}
  {#snippet foot()}<p>{reset && inv ? m.resetNotYou({ inviter: inv.inviter }) : m.notYou()}</p>{/snippet}
</AuthCard>
