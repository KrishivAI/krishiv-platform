<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new link for somebody, to invite them again or to set up their sign-in: shown this once. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/personlink.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import CopyLink from "./CopyLink.svelte";
  import type { OneUseCode } from "./model.ts";

  let {
    code,
    email,
    label,
    invitation,
    onclose,
  }: { code: OneUseCode; email: string; label: string; invitation: boolean; onclose: () => void } = $props();
  let open = $state(true);
  const date = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), day: "numeric", month: "long" }).format(
      Date.parse(code.expires_at),
    ),
  );
</script>

<FormDialog
  bind:open
  look="small"
  quiet
  other={null}
  title={invitation ? m.inviteTitle() : m.resetTitle()}
  action={m.done()}
  onsubmit={() => (open = false)}
  {onclose}
>
  <p>{m.send({ email, date })}</p>
  <CopyLink url={code.url} {label} main />
  <p class="muted">{invitation ? m.inviteNote() : m.resetNote()}</p>
</FormDialog>
