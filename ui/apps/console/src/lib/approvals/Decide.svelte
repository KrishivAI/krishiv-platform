<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The decision on a proposal, for the list and for the proposal's own page: the dialog, what the server answered,
     and what became of an approval still under way. The dialog shows the exact arguments, and Approve works only
     while it does: approving runs the change as the person who approves. -->
<script lang="ts" module>
  import type { Proposal } from "./model.ts";

  export type What = "accept" | "reject";
  type Decision = { ws: string; what: What; p: Proposal };
</script>

<script lang="ts">
  import "./approvals.css";
  import { afterNavigate } from "$app/navigation";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/approvals.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { approvalText, payloadText, plainText, refusalText, stateAt, whoText } from "./model.ts";
  import { accept, proposalQuery, proposalsKey, reject } from "./queries.ts";

  // `only`: the proposal of the page. Without it the page shows many, and an outcome names its operation.
  let { ws, now, only, busy = $bindable(false) }: { ws: string; now: number; only?: string; busy?: boolean } = $props();

  const client = useQueryClient();

  // An open dialog belongs to the proposal it was opened on: Back and Forward change the proposal under the same page,
  // and the dialog neither follows to the next one nor opens again on the way back.
  let asking = $state.raw<Decision | undefined>();
  const here = (d: Decision | undefined) => d?.ws === ws && (only === undefined || d.p.id === only);
  const asked = $derived(here(asking) ? asking : undefined);
  export const ask = (what: What, p: Proposal) => (asking = { ws, what, p });
  afterNavigate(() => (asking = undefined));

  // The proposal decided on travels with the call: its outcome is shown only where it belongs.
  const decide = createMutation(() => ({
    mutationFn: (d: Decision) => (d.what === "accept" ? accept(d.ws, d.p.id) : reject(d.ws, d.p.id)),
    // Either way the state moved, or may have: the page and the lists are read again before a second try.
    onSettled: async (_data, _error, d) => {
      await client.invalidateQueries({ queryKey: proposalsKey(d.ws) });
      if (asking?.ws === d.ws && asking.p.id === d.p.id) asking = undefined;
    },
  }));
  $effect(() => void (busy = decide.isPending));

  const last = $derived(here(decide.variables) && !decide.isPending ? decide.variables : undefined);
  // The one asked about, or else the one decided last, whose change can still be under way.
  const about = $derived(asked ?? last);
  const read = createQuery(() => ({ ...proposalQuery(ws, about?.p.id ?? ""), enabled: about !== undefined }));
  const status = $derived(asked ? stateAt(read.data ?? asked.p, now) : "");
  const payload = $derived(read.data ? payloadText(read.data.payload) : undefined);

  const said = $derived.by(() => {
    if (!last || !decide.data) return undefined;
    if (last.what === "reject") return { text: m.saidRejected(), tone: "ok" };
    return approvalText(decide.data, read.data?.id === last.p.id ? read.data : undefined);
  });
  const refused = $derived(last && decide.isError ? refusalText(decide.error) : "");
  const confirmed = () => asked && decide.mutate(asked);
</script>

{#snippet outcome(text: string)}
  <p>
    {#if only === undefined && last}<span class="mono">{last.p.target}</span>:
    {/if}{text}
  </p>
{/snippet}

<div role="status">
  {#if said}
    <div class="k-callout {said.tone === 'warn' ? 'k-callout--warn' : 'k-callout--ok'}">
      <Icon name={said.tone === "warn" ? "warn" : "check"} />
      {@render outcome(said.text)}
    </div>
  {/if}
</div>
{#if refused}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />
    {@render outcome(refused)}
  </div>
{/if}

{#snippet change(p: Proposal)}
  <p class="ap-words">{m.agentSays({ summary: plainText(p.summary) })}</p>
  {#if read.isError && !read.data}
    <ErrorState read error={read.error} onRetry={() => read.refetch()} />
  {:else if !read.data}
    <Loading lines={3} />
  {:else if payload === undefined}
    <p>{m.payloadHidden()}</p>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre
      class="k-code ap-payload"
      tabindex="0"
      role="region"
      aria-label={m.payloadLabel({ target: p.target })}>{payload}</pre>
  {/if}
{/snippet}

<Confirm
  bind:open={() => asked?.what === "accept", (open) => !open && (asking = undefined)}
  title={m.acceptTitle()}
  action={m.accept()}
  busy={decide.isPending || status !== "open" || payload === undefined}
  onconfirm={confirmed}
>
  {#if asked}
    <p>{m.acceptBody({ target: asked.p.target, agent: whoText(asked.p.proposer) })}</p>
    {@render change(asked.p)}
    <p>{m.acceptOnce()}</p>
  {/if}
</Confirm>
<Confirm
  bind:open={() => asked?.what === "reject", (open) => !open && (asking = undefined)}
  title={m.rejectTitle()}
  action={m.reject()}
  danger
  busy={decide.isPending || status !== "open"}
  onconfirm={confirmed}
>
  {#if asked}
    <p>{m.rejectBody({ target: asked.p.target, agent: whoText(asked.p.proposer) })}</p>
    {@render change(asked.p)}
  {/if}
</Confirm>
