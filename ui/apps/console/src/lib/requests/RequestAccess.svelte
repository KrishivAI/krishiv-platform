<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Request access: a link led to an item the person may know by name but not open. It shows the name, the owner, a level
     to ask for and a message, and nothing else of the item. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/requests.ts";
  import { requestLevels, type Level } from "#lib/share/levels.ts";
  import { levelWord } from "#lib/share/words.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import type { Offer } from "./offer.ts";
  import { askFor, lengthOf, MESSAGE_MAX, requestsKey } from "./queries.ts";

  /** `heading` is 2 on a page that keeps its own h1 around this. */
  let { ws, offer, heading = 1 }: { ws: string; offer: Offer; heading?: 1 | 2 } = $props();
  const id = $props.id();
  const client = useQueryClient();
  const levels = $derived(requestLevels(offer.object));
  let chosen = $state<Level>();
  const level = $derived(chosen ?? levels[0] ?? "view");
  let message = $state("");
  const count = $derived(lengthOf(message));
  let tried = $state(false);
  const tooLong = $derived(tried && count > MESSAGE_MAX);
  let field = $state<HTMLTextAreaElement>();

  /** Set at once: `isPending` turns true a moment later, and a double click would ask twice. */
  let busy = false;
  const ask = createMutation(() => ({
    mutationFn: (asked: Level) => askFor(ws, offer.object, asked, message.trim()),
    onSuccess: () => client.invalidateQueries({ queryKey: requestsKey(ws) }),
    onSettled: () => void (busy = false),
  }));

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (busy || ask.isSuccess) return;
    tried = true;
    if (count > MESSAGE_MAX) field?.focus();
    else {
      busy = true;
      ask.mutate(level);
    }
  }
</script>

<section class="ask" aria-labelledby="{id}-t">
  {#if ask.isSuccess}
    <!-- The form and its focused button are gone: the answer takes the focus, which also reads it out. -->
    <svelte:element this={`h${heading}`} id="{id}-t" tabindex="-1" {@attach (node: HTMLElement) => node.focus()}>
      {m.sentTitle()}
    </svelte:element>
    <!-- The level that was sent: the select stays open to change while the answer is on its way. -->
    <p>{m.sentBody({ level: levelWord(ask.variables), name: offer.name })}</p>
  {:else}
    <svelte:element this={`h${heading}`} id="{id}-t" class="title">{m.title({ name: offer.name })}</svelte:element>
    <p class="muted">{m.ownedBy({ owner: offer.owner, ws })}</p>
    <form class="k-panel stack" onsubmit={submit} novalidate>
      <div class="k-field">
        <label for="{id}-l">{m.ask()}</label>
        <span class="k-select-wrap">
          <select
            id="{id}-l"
            class="k-select"
            value={level}
            onchange={(e) => (chosen = levels.find((l) => l === e.currentTarget.value))}
          >
            {#each levels as l (l)}<option value={l}>{levelWord(l)}</option>{/each}
          </select><Icon name="cd" small />
        </span>
      </div>
      <div class="k-field" class:k-field--error={tooLong}>
        <label for="{id}-m">{m.message()}</label>
        <textarea
          id="{id}-m"
          class="k-textarea"
          rows="4"
          bind:this={field}
          bind:value={message}
          aria-invalid={tooLong ? "true" : undefined}
          aria-describedby={tooLong ? `${id}-e ${id}-c` : `${id}-c`}></textarea>
        {#if tooLong}<p class="k-field-msg" id="{id}-e">{m.tooLong({ max: MESSAGE_MAX })}</p>{/if}
        <p class="help" id="{id}-c">{m.count({ n: count, max: MESSAGE_MAX })}</p>
      </div>
      {#if ask.isError}<ErrorState error={ask.error} title={m.failed()} />{/if}
      <div>
        <button type="submit" class="k-btn k-btn--primary" disabled={ask.isPending}>
          {ask.isPending ? m.sending() : m.send()}
        </button>
      </div>
      <p class="muted">{m.notice()}</p>
    </form>
  {/if}
  <p><a href={resolve("/(app)/w/[ws]", { ws })}>{m.home()}</a></p>
</section>

<style>
  .ask {
    display: grid;
    gap: var(--space-3);
    max-width: 36rem;
  }
  .title {
    overflow-wrap: anywhere;
  }
</style>
