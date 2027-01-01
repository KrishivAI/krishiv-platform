<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Set up an authenticator app: its key, then one code back. Loaded when there is a key to show, for the page's size
     budget. The page forgets `enrolment` when this closes, which takes this and the typed code off the page. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import { otpauthUri } from "#lib/auth/ceremony.ts";
  import { signInError } from "#lib/auth/errors.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/profile.ts";

  type Enrolled = components["schemas"]["Enrolled"];

  let {
    open = $bindable(false),
    enrolment,
    onenrolled,
    onsettled,
  }: {
    open?: boolean;
    enrolment: components["schemas"]["TotpEnrolment"];
    /** The server took the code. */
    onenrolled: (answer: Enrolled) => void;
    /** The server answered, or did not. */
    onsettled: () => unknown;
  } = $props();

  const id = $props.id();
  let code = $state("");
  const appUri = $derived.by(() => {
    try {
      return otpauthUri(enrolment.uri);
    } catch {
      return undefined;
    }
  });
  const finish = createMutation(() => ({
    ...SECRET,
    mutationFn: async (sent: { challenge_id: string; code: string }) =>
      body(await api.POST("/api/v1/me/credentials/totp:finish", { body: sent })),
    onSuccess: (answer: Enrolled) => {
      onenrolled(answer);
      finish.reset();
    },
    onSettled: onsettled,
  }));
  function confirm() {
    if (code.trim() === "") return;
    finish.mutate({ challenge_id: enrolment.challenge_id, code: code.trim() });
  }
</script>

<Confirm
  bind:open
  title={m.totpTitle()}
  action={m.confirm()}
  busy={finish.isPending || code.trim() === ""}
  onconfirm={confirm}
>
  <p>{m.totpBody()}</p>
  <div class="k-field">
    <span class="k-label">{m.totpKey()}</span>
    <code class="k-code p-secret">{enrolment.secret}</code>
  </div>
  {#if appUri}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an otpauth: address opens the person's app -->
    <a class="k-btn" href={appUri}>{m.totpOpen()}</a>
  {/if}
  <div class="k-field">
    <label for="{id}-code">{m.codeLabel()}</label>
    <input id="{id}-code" class="k-input" bind:value={code} inputmode="numeric" autocomplete="one-time-code" />
  </div>
  {#if finish.isError}<p class="k-field-msg" role="alert">{signInError(finish.error, "code")}</p>{/if}
</Confirm>
