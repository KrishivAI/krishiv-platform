<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The forced second step: a restricted session adds a passkey or a one-time code before any other
     page, at setup, after an invitation and at a sign-in that finds none. These are the only routes such a session
     may call (rule 2): `POST /api/v1/me/credentials/passkey:begin|finish` or `…/totp:begin|finish`, each `:finish`
     naming its `:begin`'s `challenge_id`. The first enrolment's ten recovery codes are shown once. `kind` is the only
     kind the install allows; without it the person picks one of the two, which starts it. A `401` from a `:begin` means the session is gone (the
     window ended): `onSessionEnded` takes the person back to sign in, since every retry here would fail alike.
     While this release
     serves no one-time codes (`served.ts`), a passkey is the only second step: no choice, no recovery codes (the
     server's are not shown, since nothing takes them), and one line on getting back in after a
     lost passkey; a browser without passkeys is told to use one that has them. `app` is whether this install takes an
     authenticator app now (`authenticator_app` of the sign-in methods); without one a passkey is the only choice. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/auth.ts";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import AuthHead from "./AuthHead.svelte";
  import AuthNotice from "./AuthNotice.svelte";
  import { begin, enrolPasskey, otpauthUri, SessionEnded } from "./ceremony";
  import type { Credential } from "./errors";
  import FormError from "./FormError.svelte";
  import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "./served";
  import { passkeysAvailable } from "./webauthn";

  type Kind = "passkey" | "totp";
  type Enrolment = components["schemas"]["TotpEnrolment"];
  type Enrolled = components["schemas"]["Enrolled"];

  let {
    kind: chosen,
    onDone,
    onSessionEnded,
    app = true,
  }: { kind?: Kind; onDone: () => void; onSessionEnded: () => void; app?: boolean } = $props();

  const canPasskey = passkeysAvailable();
  const apps = AUTHENTICATOR_APP_SERVED && untrack(() => app);
  // A page passes `passkey` when the install allows nothing else (`passkey_only`, rule 3). A browser without passkeys
  // cannot go on then: say so.
  const passkeyNeeded = (untrack(() => chosen) === "passkey" || !apps) && !canPasskey;
  // What the one button starts, where there is no choice.
  const only: Kind = apps && (untrack(() => chosen) === "totp" || !canPasskey) ? "totp" : "passkey";
  let stage: "choose" | "code" | "codes" = $state("choose");
  let enrolment: Enrolment | undefined = $state();
  let code = $state("");
  let codes: string[] = $state([]);
  let busy = $state(false);
  let copied = $state(false);
  let error: unknown = $state(undefined);
  let failedWith: Credential = $state("passkey");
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

  function start(kind: Kind) {
    if (busy) return;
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
  <AuthHead title={m.codesTitle()} lead={m.codesBody()} />
  <ul class="auth-codes mono" aria-label={m.codesTitle()}>
    {#each codes as c (c)}<li>{c}</li>{/each}
  </ul>
  <button class="k-btn" type="button" onclick={copyCodes}>
    <Icon name={copied ? "check" : "copy"} />{copied ? m.codesCopied() : m.codesCopy()}
  </button>
  <button class="k-btn k-btn--primary" type="button" onclick={onDone}>{m.codesDone()}</button>
{:else if stage === "code" && enrolment}
  <AuthHead title={m.enrolTitle()} lead={m.totpBody()} />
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
          class="k-input auth-digits"
          bind:value={code}
          inputmode="numeric"
          autocomplete="one-time-code"
          required
        />{/snippet}
    </Field>
    <button class="k-btn k-btn--primary" disabled={busy}>{m.next()}</button>
  </form>
{:else if passkeyNeeded}
  <AuthHead title={m.enrolTitle()} />
  <AuthNotice title={m.noPasskeyTitle()} line={apps ? m.passkeyNeeded() : m.passkeyRequired()} />
{:else if !chosen && canPasskey && apps}
  <AuthHead title={m.enrolTitle()} lead={m.enrolBody()} />
  <ul class="k-list">
    <ListRow icon="key" name={m.enrolPasskey()} line={m.enrolPasskeyLine()} onselect={() => start("passkey")} />
    <ListRow icon="lock" name={m.enrolTotp()} line={m.enrolTotpLine()} onselect={() => start("totp")} />
  </ul>
{:else}
  <AuthHead title={m.enrolTitle()} lead={only === "passkey" ? m.enrolPasskeyBody() : m.enrolBody()}>
    {#if !AUTHENTICATOR_APP_SERVED}<p>{m.recoverHow()}</p>{/if}
  </AuthHead>
  <button class="k-btn k-btn--primary" type="button" disabled={busy} onclick={() => start(only)}>
    {#if only === "passkey"}<Icon name="key" />{m.addPasskey()}{:else}{m.next()}{/if}
  </button>
{/if}
{#if error !== undefined}<FormError {error} credential={failedWith} />{/if}
