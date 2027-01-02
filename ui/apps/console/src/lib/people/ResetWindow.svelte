<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Asks before somebody's sign-in, or only their second step, is reset, and how they get the new link. By email only
     where a mail server is set up, and to an address the admin types: the page does not fill in the stored one, so that
     an admin who was fooled into a reset has to know whose mailbox it is. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/resetsignin.ts";
  import { mailQuery } from "#lib/mail/query.ts";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Radios from "#lib/ui/Radios.svelte";

  let {
    open = $bindable(false),
    wrong = $bindable(false),
    name,
    second,
    busy,
    onreset,
  }: {
    open?: boolean;
    /** The server said that the address is not theirs; nothing was reset. */
    wrong?: boolean;
    name: string;
    /** Only the second step. */
    second: boolean;
    busy: boolean;
    /** With the address when the link is to be emailed. */
    onreset: (emailTo: string | undefined) => void;
  } = $props();

  // Could not be read: the link is shown, which always works.
  const mail = createQuery(() => mailQuery());
  let way = $state<"show" | "email">("show");
  let address = $state("");
  let sent = $state(false);
  const byEmail = $derived(Boolean(mail.data) && way === "email");
  const problem = $derived.by(() => {
    if (wrong) return m.addressWrong({ name });
    return sent && !address.includes("@") ? m.addressRequired() : undefined;
  });

  function submit() {
    sent = true;
    if (!byEmail) return onreset(undefined);
    if (address.includes("@")) onreset(address.trim());
  }
</script>

<FormDialog
  bind:open
  look="window"
  danger
  title={second ? m.secondTitle({ name }) : m.title({ name })}
  action={m.reset()}
  busy={busy || mail.isPending}
  locked={busy}
  onsubmit={submit}
>
  <p>{second ? m.secondBody({ name }) : m.body({ name })}</p>
  {#if mail.isPending}
    <Loading lines={2} />
  {:else if mail.data}
    <Radios
      label={m.way({ name })}
      options={[
        { value: "show", label: m.show(), line: m.showLine() },
        { value: "email", label: m.email(), line: m.emailLine() },
      ]}
      bind:value={way}
      disabled={busy}
    />
    {#if byEmail}
      <Field label={m.address({ name })} hint={problem ? undefined : m.addressHelp()} error={problem}>
        {#snippet control(at)}
          <input
            class="k-input"
            {...at}
            type="email"
            autocomplete="off"
            autocapitalize="off"
            spellcheck="false"
            disabled={busy}
            bind:value={address}
            oninput={() => (wrong = false)}
          />
        {/snippet}
      </Field>
    {/if}
  {/if}
</FormDialog>
