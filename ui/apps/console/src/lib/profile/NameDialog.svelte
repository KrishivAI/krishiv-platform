<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Change one name, yours, a passkey's or the organization's. Loaded when first opened, for the page's size budget. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import * as m from "#lib/i18n/gen/profile.ts";
  import type { Naming } from "#lib/profile/names.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";

  let { open = $bindable(false), naming }: { open?: boolean; naming: Naming } = $props();

  const id = $props.id();
  let typed = $state("");
  let error = $state("");
  // Each opening starts from the name as it is, without the last try's error.
  $effect(() => {
    if (!open) return;
    untrack(() => {
      typed = naming.current();
      error = "";
      save.reset();
    });
  });
  // A refused field gets the focus, so that a screen reader says it with its error.
  function refuse(text: string) {
    error = text;
    document.getElementById(id)?.focus();
  }
  const save = createMutation(() => ({
    mutationFn: (name: string) => naming.save(name),
    onSuccess: () => {
      open = false;
    },
    onError: (e: unknown) => refuse(naming.refused(e)),
  }));
  function confirm() {
    const name = typed.trim();
    // The server's rule for a trimmed name.
    const problem = naming.problem
      ? naming.problem(name)
      : name === "" || [...name].length > 255
        ? m.nameRule()
        : undefined;
    if (problem) refuse(problem);
    else if (name === naming.current()) open = false;
    else save.mutate(name);
  }
</script>

<FormDialog bind:open title={naming.title} action={m.save()} busy={save.isPending} onsubmit={confirm}>
  <Field label={m.nameLabel()} {id} {error}>
    {#snippet control(at)}
      <input class="k-input" {...at} bind:value={typed} autocomplete={naming.autocomplete} />
    {/snippet}
  </Field>
</FormDialog>
