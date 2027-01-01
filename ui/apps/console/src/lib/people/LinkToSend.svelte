<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A one-use link and what became of its email. Copying is the main thing to do unless the mail server took the email. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/personlink.ts";
  import { mayArrive, reasonOf } from "#lib/mail/reason.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import CopyLink from "./CopyLink.svelte";
  import type { OneUseCode } from "./model.ts";
  import "#lib/health/system.css";

  let {
    code,
    name,
    email,
    label,
    date,
    invitation,
    note,
  }: {
    code: OneUseCode;
    name: string;
    email: string;
    label: string;
    date: string;
    invitation: boolean;
    /** What is said below an invitation's link when no email was tried. */
    note?: string;
  } = $props();
  const outcome = $derived(code.email.outcome);
  const late = $derived(mayArrive(code.email.reason));
  const why = $derived.by(() => {
    if (late) return m.lateText({ name });
    const reason = reasonOf(code.email.reason).what;
    return invitation ? m.notSentInvite({ reason, name }) : m.notSentReset({ reason, name });
  });
  const give = $derived.by(() => {
    if (!invitation) return m.sendReset({ name });
    // The server sent nothing because the address may no longer be theirs: it is not named here either.
    return outcome === "not_requested" ? m.sendOld({ name, date }) : m.send({ email, date });
  });
</script>

{#if outcome === "sent"}
  <p>{invitation ? m.emailed({ email }) : m.resetEmailed({ email })}</p>
{:else if outcome === "failed"}
  <div class="k-error sy-warn" role="alert">
    <Icon name="warn" />
    <h3>{late ? m.late() : m.notSent()}</h3>
    <p>{why}</p>
  </div>
{:else}
  <p>{give}</p>
{/if}
<CopyLink url={code.url} {label} main={outcome !== "sent"} />
<p class="muted">{outcome === "sent" || outcome === "failed" || !invitation ? m.worksOnce({ date }) : note}</p>
