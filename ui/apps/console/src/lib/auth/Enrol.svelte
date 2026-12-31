<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The forced second step: a restricted session adds a passkey or a one-time code before any other
     page, at setup, after an invitation and at a sign-in that finds none. These are the only routes such a session
     may call (rule 2): `POST /api/v1/me/credentials/passkey:begin|finish` or `…/totp:begin|finish`, each `:finish`
     naming its `:begin`'s `challenge_id`. The first enrolment's ten recovery codes are shown once. `kind` is the
     choice the page already asked for; without it this asks. A `401` from a `:begin` means the session is gone (the
     window ended): `onSessionEnded` takes the person back to sign in, since every retry here would fail alike.
     `steps` (setup, a three-page flow) puts "Step 2 of 3" and "Step 3 of 3" above the titles. While this release
     serves no one-time codes (`served.ts`), a passkey is the only second step: no choice, no recovery codes (the
     server's are not shown, since nothing takes them), a two-page setup, and one line on getting back in after a
     lost passkey; a browser without passkeys is told to use one that has them. `app` is whether this install takes an
     authenticator app now (`authenticator_app` of the sign-in methods); without one a passkey is the only choice.
     `consoleUrl` is the console's own address: at another one no passkey can be added (address.ts), and the page says
     where. `email` is the address the account signs in with, told after an invitation, which had it masked. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/auth.ts";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { consolePath } from "#lib/nav.ts";
  import { atOwnAddress } from "./address";
  import AuthHead from "./AuthHead.svelte";
  import { begin, enrolPasskey, otpauthUri, SessionEnded } from "./ceremony";
  import type { Credential } from "./errors";
  import FormError from "./FormError.svelte";
  import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "./served";
  import { passkeysAvailable } from "./webauthn";
  import WrongAddress from "./WrongAddress.svelte";

  type Kind = "passkey" | "totp";
  type Enrolment = components["schemas"]["TotpEnrolment"];
  type Enrolled = components["schemas"]["Enrolled"];

  let {
    kind: chosen,
    onDone,
    onSessionEnded,
    steps = false,
    app = true,
    consoleUrl,
    email,
  }: {
    kind?: Kind;
    onDone: () => void;
    onSessionEnded: () => void;
    steps?: boolean;
    app?: boolean;
    consoleUrl?: string | undefined;
    email?: string | undefined;
  } = $props();

  // The session holds at this address only: there, the person signs in first and lands on this step again.
  const elsewhere = atOwnAddress(
    untrack(() => consoleUrl),
    consolePath("/login"),
  );
  const canPasskey = !elsewhere && passkeysAvailable();
  const apps = AUTHENTICATOR_APP_SERVED && untrack(() => app);
  // A page passes `passkey` when the person chose it (only offered where the browser can) or when the install allows
  // nothing else (`passkey_only`, rule 3). On a browser without passkeys the second case cannot go on: say so.
  const passkeyNeeded = (untrack(() => chosen) === "passkey" || !apps) && !canPasskey;
  let kind: Kind = $state(apps && (untrack(() => chosen) === "totp" || !canPasskey) ? "totp" : "passkey");
  let stage: "choose" | "code" | "codes" = $state("choose");
  let enrolment: Enrolment | undefined = $state();
  let code = $state("");
  let codes: string[] = $state([]);
  let busy = $state(false);
  let copied = $state(false);
  let error: unknown = $state(undefined);
  let failedWith: Credential = $state("passkey");
  const second = $derived(steps ? (RECOVERY_CODES_SERVED ? m.stepSecond() : m.stepSecondOfTwo()) : undefined);
  // The app's address, only when it is an otpauth: one (anything else is not shown as a link).
  const appUri = $derived.by(() => {
    try {
      return enrolment ? otpauthUri(enrolment.uri) : undefined;
    } catch {
      return undefined;
    }
  });

  async function step(credential: Credential, work: () => Promise<void>) {
    busy = true;
    error = undefined;
    try {
      await work();
    } catch (e) {
      if (e instanceof SessionEnded) return onSessionEnded();
      failedWith = credential;
      error = e;
    } finally {
      busy = false;
    }
  }

  function enrolled(done: Enrolled) {
    codes = RECOVERY_CODES_SERVED ? done.recovery_codes : [];
    if (codes.length) stage = "codes";
    else onDone();
  }

  function start(event: SubmitEvent) {
    event.preventDefault();
    if (kind === "passkey") {
      void step("passkey", async () => enrolled(await enrolPasskey()));
    } else {
      void step("code", async () => {
        enrolment = await begin(async () => body(await api.POST("/api/v1/me/credentials/totp:begin")));
        stage = "code";
      });
    }
  }

  function submitCode(event: SubmitEvent) {
    event.preventDefault();
    const challenge_id = enrolment?.challenge_id;
    if (!challenge_id) return;
    void step("code", async () =>
      enrolled(
        body(await api.POST("/api/v1/me/credentials/totp:finish", { body: { challenge_id, code: code.trim() } })),
      ),
    );
  }

  async function copyCodes() {
    try {
      await navigator.clipboard.writeText(codes.join("\n"));
      copied = true;
    } catch {
      // No clipboard: the codes are on the page to select by hand.
    }
  }
</script>

{#if stage === "codes"}
  <AuthHead title={m.codesTitle()} step={steps ? m.stepCodes() : undefined} lead={m.codesBody()} />
  <ul class="auth-codes mono" aria-label={m.codesTitle()}>
    {#each codes as c (c)}<li>{c}</li>{/each}
  </ul>
  <button class="k-btn" type="button" onclick={copyCodes}>
    <Icon name={copied ? "check" : "copy"} />{copied ? m.codesCopied() : m.codesCopy()}
  </button>
  <button class="k-btn k-btn--primary" type="button" onclick={onDone}>{m.codesDone()}</button>
{:else if stage === "code" && enrolment}
  <AuthHead title={m.enrolTitle()} step={second} lead={m.totpBody()} />
  <div class="k-field">
    <span class="k-label">{m.totpKey()}</span>
    <code class="k-code auth-secret">{enrolment.secret}</code>
  </div>
  {#if appUri}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an otpauth: address opens the person's app -->
    <a class="k-btn" href={appUri}>{m.totpOpen()}</a>
  {/if}
  <form class="stack" onsubmit={submitCode}>
    <Field label={m.codeLabel()} id="enrol-code">
      {#snippet control(at)}<input
          {...at}
          class="k-input"
          bind:value={code}
          inputmode="numeric"
          autocomplete="one-time-code"
          required
        />{/snippet}
    </Field>
    <button class="k-btn k-btn--primary" disabled={busy}>{m.next()}</button>
  </form>
{:else if passkeyNeeded}
  <AuthHead title={m.enrolTitle()} step={second}>
    {#if !elsewhere}<p role="alert">{apps ? m.passkeyNeeded() : m.passkeyRequired()}</p>{/if}
  </AuthHead>
  {#if elsewhere}<WrongAddress href={elsewhere} />{/if}
{:else}
  <AuthHead title={m.enrolTitle()} step={second} lead={apps ? m.enrolBody() : m.enrolPasskeyBody()}>
    {#if email}<p>{m.signInAs({ email })}</p>{/if}
    {#if !AUTHENTICATOR_APP_SERVED}<p class="muted">{m.recoverHow()}</p>{/if}
  </AuthHead>
  {#if elsewhere}<WrongAddress href={elsewhere} />{/if}
  <form class="stack" onsubmit={start}>
    {#if !chosen && canPasskey && apps}
      <fieldset class="auth-choice">
        <legend class="k-label">{m.enrolLegend()}</legend>
        <label class="k-check">
          <input type="radio" name="second-step" bind:group={kind} value="passkey" />{m.enrolPasskey()}
        </label>
        <label class="k-check">
          <input type="radio" name="second-step" bind:group={kind} value="totp" />{m.enrolTotp()}
        </label>
      </fieldset>
    {/if}
    <button class="k-btn k-btn--primary" disabled={busy}>
      {#if kind === "passkey"}<Icon name="lock" />{m.addPasskey()}{:else}{m.next()}{/if}
    </button>
  </form>
{/if}
{#if error !== undefined}<FormError {error} credential={failedWith} onlyWay={!apps || chosen !== undefined} />{/if}
