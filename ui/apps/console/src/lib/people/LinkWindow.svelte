<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new link for somebody, to invite them again or to set up their sign-in: shown this once. Where it was emailed it is
     here for when the email does not arrive; where it could not be, that is said first. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/personlink.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import LinkToSend from "./LinkToSend.svelte";
  import type { OneUseCode } from "./model.ts";

  let {
    code,
    name,
    email,
    label,
    invitation,
    onclose,
  }: {
    code: OneUseCode;
    name: string;
    email: string;
    label: string;
    invitation: boolean;
    onclose: () => void;
  } = $props();
  let open = $state(true);
  const sent = $derived(code.email.outcome === "sent");
  // A reset link lasts a day: its time is said too.
  const date = $derived(
    new Intl.DateTimeFormat(locale(), {
      timeZone: timeZone(),
      day: "numeric",
      month: "long",
      ...(invitation ? {} : { hour: "numeric", minute: "2-digit" }),
    }).format(Date.parse(code.expires_at)),
  );
  const title = $derived.by(() => {
    if (!invitation) return m.resetTitle();
    return sent ? m.inviteSent() : m.inviteTitle();
  });
</script>

<FormDialog
  bind:open
  look="small"
  quiet={!sent}
  other={null}
  {title}
  action={m.done()}
  onsubmit={() => (open = false)}
  {onclose}
>
  <LinkToSend {code} {name} {email} {label} {date} {invitation} note={m.inviteNote()} />
</FormDialog>
