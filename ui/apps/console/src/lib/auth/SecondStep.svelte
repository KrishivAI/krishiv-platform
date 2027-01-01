<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The second step after a password: a one-time code or a recovery code
     (`POST /api/v1/auth/totp`), or the person's passkey (`passkey:begin`, the browser, `passkey:finish`). `steps` is
     the answer's list of what this person has enrolled: only those are offered, so nobody is asked for a code of an
     app they never added; without a list both are. The passkey also needs a browser that can use one: a person with a
     passkey only is told to open such a browser. The field takes a one-time code (digits, a phone's number pad) or,
     after "Use a recovery code", one of the ten recovery codes (letters and digits, `abcd-efgh-…`, which the server
     takes in any case, with or without the dashes): someone who lost their phone must be able to type one on a phone.
     Without an app the field opens only then. A refused recovery code has its own sentence, and the page says who
     helps when both are gone. -->
<script lang="ts">
  import { tick, untrack } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/auth.ts";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import AuthHead from "./AuthHead.svelte";
  import AuthNotice from "./AuthNotice.svelte";
  import { signWithPasskey } from "./ceremony";
  import type { Credential } from "./errors";
  import FormError from "./FormError.svelte";
  import { offered, type SignIn } from "./flow";
  import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "./served";
  import { passkeysAvailable } from "./webauthn";

  let { onStep, steps }: { onStep: (step: SignIn) => void; steps?: readonly string[] } = $props();

  // Fixed for the life of the page: a new answer is a new stage.
  const enrolled = offered(untrack(() => steps));
  const app = AUTHENTICATOR_APP_SERVED && enrolled.app;
  const passkey = enrolled.passkey && passkeysAvailable();
  let code = $state("");
  let recovery = $state(false);
  let field: HTMLInputElement | undefined = $state();
  let busy = $state(false);
  let error: unknown = $state(undefined);
  let failedWith: Credential = $state("code");
  // A code is typed: the app's, or a recovery code once the person asked for it.
  const typed = $derived(app || recovery);
  const title = $derived(recovery ? m.recoveryTitle() : app ? m.codeTitle() : m.secondTitle());
  const lead = $derived(recovery ? m.recoveryBody() : app ? m.codeBody() : m.secondBody());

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
    // Without an app the field appears only now.
    void tick().then(() => field?.focus());
  }

  function usePasskey() {
    void run("passkey", signWithPasskey);
  }
</script>

<AuthHead {title} lead={passkey || app || recovery ? lead : undefined} />
{#if !passkey && !app}<AuthNotice title={m.noPasskeyTitle()} line={m.passkeyRequired()} />{/if}
{#if typed}
  <form class="stack" onsubmit={submitCode}>
    <Field label={recovery ? m.recoveryLabel() : m.codeLabel()} id="second-code">
      {#snippet control(at)}<input
          {...at}
          class={["k-input", recovery ? "mono" : "auth-digits"]}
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
    <button class="k-btn k-btn--primary" disabled={busy}>{m.next()}</button>
  </form>
{/if}
{#if passkey}
  <button
    class={["k-btn", typed ? "k-btn--ghost" : "k-btn--primary"]}
    type="button"
    disabled={busy}
    onclick={usePasskey}
  >
    {#if typed}{m.passkeyInstead()}{:else}<Icon name="key" />{m.usePasskey()}{/if}
  </button>
{/if}
{#if RECOVERY_CODES_SERVED && (app || !recovery)}
  <button class="k-btn k-btn--ghost" type="button" disabled={busy} onclick={switchKind}>
    {recovery ? m.useAppCode() : app ? m.useRecovery() : m.useRecoveryCode()}
  </button>
{/if}
{#if error !== undefined}<FormError {error} credential={failedWith} />{/if}
<div class="auth-foot">
  <p>{app ? m.noRecovery() : RECOVERY_CODES_SERVED ? m.noRecoveryPasskey() : m.recoverHow()}</p>
</div>
