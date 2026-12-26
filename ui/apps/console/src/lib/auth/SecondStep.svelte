<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The second step after a password: a one-time code or a recovery code
     (`POST /api/v1/auth/totp`), or the person's passkey (`passkey:begin`, the browser, `passkey:finish`). The
     answer names no list of steps, so the code field is always offered and the passkey button
     whenever this browser can use one. The field takes a one-time code (digits, a phone's number pad) or, after
     "Use a recovery code", one of the ten recovery codes (letters and digits, `abcd-efgh-…`, which the server takes in
     any case, with or without the dashes): someone who lost their phone must be able to type one on a phone.
     A refused recovery code has its own sentence, and the page says who helps when both are gone. While this
     release serves no authenticator app (`served.ts`), the passkey is offered, the recovery-code field opens on
     "Use a recovery code" (a browser without passkeys is also told to use one that has them), and the foot says how
     to get back in after a lost passkey. -->
<script lang="ts">
  import { tick } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/auth.ts";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import AuthHead from "./AuthHead.svelte";
  import { signWithPasskey } from "./ceremony";
  import type { Credential } from "./errors";
  import FormError from "./FormError.svelte";
  import type { SignIn } from "./flow";
  import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "./served";
  import { passkeysAvailable } from "./webauthn";

  let { onStep }: { onStep: (step: SignIn) => void } = $props();

  const passkey = passkeysAvailable();
  let code = $state("");
  let recovery = $state(false);
  let field: HTMLInputElement | undefined = $state();
  let busy = $state(false);
  let error: unknown = $state(undefined);
  let failedWith: Credential = $state("code");

  async function run(kind: Credential, work: () => Promise<SignIn>) {
    busy = true;
    error = undefined;
    try {
      onStep(await work());
    } catch (e) {
      failedWith = kind;
      error = e;
    } finally {
      busy = false;
    }
  }

  function submitCode(event: SubmitEvent) {
    event.preventDefault();
    void run(recovery ? "recovery" : "code", async () =>
      body(await api.POST("/api/v1/auth/totp", { body: { code: code.trim() } })),
    );
  }

  // Switches between the app's code and a recovery code: what was typed and its refusal belong to the other kind.
  function switchKind() {
    recovery = !recovery;
    code = "";
    error = undefined;
    // Without app codes the field appears only now.
    void tick().then(() => field?.focus());
  }

  function usePasskey() {
    void run("passkey", signWithPasskey);
  }
</script>

<AuthHead title={m.secondTitle()} lead={m.secondBody()} />
{#if !passkey && !AUTHENTICATOR_APP_SERVED}
  <p role="alert">{m.passkeyRequired()}</p>
{/if}
{#if passkey}
  <button class="k-btn k-btn--primary k-btn--lg" type="button" disabled={busy} onclick={usePasskey}>
    <Icon name="lock" />{m.usePasskey()}
  </button>
{/if}
{#if AUTHENTICATOR_APP_SERVED}<form class="stack" onsubmit={submitCode}>
    <Field label={recovery ? m.recoveryLabel() : m.codeLabel()} id="second-code">
      {#snippet control(at)}<input
          {...at}
          class={["k-input", recovery && "mono"]}
          bind:this={field}
          bind:value={code}
          inputmode={recovery ? "text" : "numeric"}
          autocomplete={recovery ? "off" : "one-time-code"}
          autocapitalize={recovery ? "none" : undefined}
          spellcheck={recovery ? false : undefined}
          placeholder={recovery ? m.recoveryExample() : undefined}
          required
        />{/snippet}
    </Field>
    <button class="k-btn k-btn--ghost auth-switch" type="button" disabled={busy} onclick={switchKind}>
      {recovery ? m.useAppCode() : m.useRecovery()}
    </button>
    <button class={["k-btn", !passkey && "k-btn--primary"]} disabled={busy}>{m.next()}</button>
  </form>{:else if RECOVERY_CODES_SERVED}
  <button class="k-btn k-btn--ghost auth-switch" type="button" disabled={busy} onclick={switchKind}>
    {m.useRecovery()}
  </button>
{/if}
{#if error !== undefined}<FormError {error} credential={failedWith} />{/if}
<div class="auth-foot">
  <p>{AUTHENTICATOR_APP_SERVED ? m.noRecovery() : m.recoverHow()}</p>
</div>
