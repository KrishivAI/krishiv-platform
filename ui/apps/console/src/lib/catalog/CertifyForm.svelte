<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Certifies or deprecates a table or view, changes what was said of it, or takes the mark off. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { onMount } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/certify.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { type Certification, idIn } from "./certification.ts";
  import {
    certificationBody,
    type CertifyDraft,
    type CertifyProblems,
    certifyRefusal,
    noteProblem,
    removeCertification,
    replacementOf,
    setCertification,
  } from "./certify.ts";
  import { catalogKeys as keys } from "./keys.ts";
  import { lookupQuery } from "./objects.ts";
  import { objectQuery } from "./queries.ts";

  let {
    ws,
    object,
    current,
    open = $bindable(false),
    onsaved,
  }: {
    ws: string;
    /** `<kind>/<id>`. */
    object: string;
    /** What is said of it now. */
    current: Certification | undefined;
    open?: boolean;
    onsaved: (said: string) => void;
  } = $props();

  const client = useQueryClient();
  // svelte-ignore state_referenced_locally
  const before = current;
  const draft = $state<CertifyDraft>({
    choice: before?.status === "deprecated" ? "deprecated" : "certified",
    note: before?.note ?? "",
    replacement: "",
  });
  let wrong = $state.raw<CertifyProblems>({});
  // The certification names its replacement by id only; the form cannot be saved before the name is there, or saving
  // would drop it.
  let reading = $state(before?.replacement != null);
  let unread = $state(false);
  onMount(async () => {
    if (before?.replacement == null) return;
    try {
      draft.replacement = (
        await client.fetchQuery({ ...objectQuery(ws, idIn(before.replacement)), retry: false })
      ).full_name;
    } catch {
      unread = true;
    }
    reading = false;
  });

  async function look(name: string) {
    try {
      return (await client.fetchQuery({ ...lookupQuery(ws, name), staleTime: 0, retry: false })).items;
    } catch (error) {
      if (error instanceof ApiError && error.status === 404) return [];
      throw error;
    }
  }

  /** Resolves to what to say, or to nothing with what is wrong shown. */
  async function send(asked: CertifyDraft): Promise<string | undefined> {
    if (asked.choice === "none") {
      await removeCertification(ws, object);
      return m.saidNone();
    }
    const name = asked.choice === "deprecated" ? asked.replacement.trim() : "";
    let replacement: string | undefined;
    if (name !== "") {
      let found;
      try {
        found = replacementOf(await look(name), object);
      } catch {
        found = { problem: m.replacementUnchecked() };
      }
      if ("problem" in found) {
        wrong = { replacement: found.problem };
        return undefined;
      }
      replacement = found.ref;
    }
    await setCertification(ws, object, certificationBody(asked, replacement));
    return asked.choice === "deprecated" ? m.saidDeprecated() : m.saidCertified();
  }

  const save = createMutation(() => ({
    mutationFn: send,
    onSuccess: async (said: string | undefined) => {
      if (said === undefined) return;
      await client.invalidateQueries({ queryKey: keys.certifications(ws) });
      open = false;
      onsaved(said);
    },
    // A request whose answer was lost may have landed.
    onError: () => client.invalidateQueries({ queryKey: keys.certifications(ws) }),
  }));

  function submit() {
    const note = draft.choice === "none" ? undefined : noteProblem(draft.note);
    wrong = note === undefined ? {} : { note };
    if (note === undefined) save.mutate({ ...draft });
  }
</script>

<FormDialog bind:open title={m.title()} action={m.save()} busy={reading || save.isPending} onsubmit={submit}>
  <Field label={m.status()}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={draft.choice}>
          <option value="certified">{m.certified()}</option>
          <option value="deprecated">{m.deprecated()}</option>
          {#if before}<option value="none">{m.none()}</option>{/if}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
  {#if draft.choice !== "none"}
    <Field label={m.note()} help={m.noteHelp()} error={wrong.note}>
      {#snippet control(at)}
        <textarea class="k-input" rows="3" {...at} bind:value={draft.note}></textarea>
      {/snippet}
    </Field>
  {/if}
  {#if draft.choice === "deprecated"}
    <Field label={m.replacement()} hint={m.replacementHint()} error={wrong.replacement}>
      {#snippet control(at)}
        <input class="k-input" autocomplete="off" spellcheck="false" {...at} bind:value={draft.replacement} />
      {/snippet}
    </Field>
    {#if unread}
      <div class="k-callout k-callout--warn">
        <Icon name="warn" />
        <p>{m.replacementLost()}</p>
      </div>
    {/if}
  {/if}
  {#if save.isError}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <p>{certifyRefusal(save.error)}</p>
    </div>
  {/if}
</FormDialog>
