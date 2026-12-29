<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Who may use one object, for a person who does not manage it: the lists of the Share dialog's panel without its
     controls. -->
<script lang="ts">
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { endText } from "#lib/access/ends.ts";
  import { kindWord } from "#lib/access/members.ts";
  import { roleWord } from "#lib/access/model.ts";
  import { nameOf } from "#lib/access/name.ts";
  import { grantsQuery } from "#lib/access/objects.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/share.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { kindOf } from "./levels.ts";
  import { parentsQuery } from "./parents.ts";
  import { direct, inherited, type Inherited, type Person } from "./people.ts";
  import { kindName, levelWord, pageOf } from "./words.ts";

  let { ws, object, name }: { ws: string; object: string; name: string } = $props();
  const id = $props.id();
  const client = useQueryClient();
  const PAGE = 50;

  const me = createQuery(() => meQuery());
  const grants = createQuery(() => grantsQuery(ws, object, ""));
  const parents = createQuery(() => parentsQuery(client, ws, kindOf(object), name));

  // A grant that ends while the page is open leaves the list within half a minute.
  let clock = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (clock = Date.now()), 30_000);
    return () => clearInterval(timer);
  });
  const now = $derived(Math.max(clock, grants.dataUpdatedAt));
  const owner = $derived(grants.data?.owner);
  const people = $derived(direct(object, grants.data?.items ?? [], owner?.id, now));
  const elsewhere = $derived(inherited(object, grants.data?.items ?? [], now));
  let most = $state(PAGE);

  /** Where inherited access comes from, with its page where it has one. */
  function origin(from: Inherited["from"]): { text: string; href?: string | undefined } {
    if (typeof from === "object" && "role" in from) return { text: m.fromRole({ role: roleWord(from.role) }) };
    if (typeof from !== "object" || !("inherited_from" in from)) return { text: m.fromOther() };
    const ref = from.inherited_from;
    if (kindOf(ref) === "workspace") {
      return { text: severalWorkspaces() ? m.fromParent({ parent: ws }) : m.fromOnlyWorkspace() };
    }
    const parent = parents.data?.find((p) => p.object === ref);
    if (!parent) return { text: m.fromParent({ parent: kindName(kindOf(ref)) }) };
    return { text: m.fromParent({ parent: parent.name }), href: pageOf(ws, parent.kind, parent.name) };
  }
  const called = (p: Person["who"]) => (p.id === me.data?.id ? `${nameOf(p)} ${m.you()}` : nameOf(p));
  /** What stands behind a name: a team or an agent said as such, what "Custom" holds, what may be created, the end. */
  const notes = (p: Person) =>
    [
      ...(p.who.kind === "person" ? [] : [kindWord(p.who.kind)]),
      ...(p.level === undefined && p.verbs.length > 0 ? [m.verbs({ verbs: p.verbs.join(", ") })] : []),
      ...(p.creates.length > 0 ? [m.creates({ kinds: p.creates.map(kindName).join(", ") })] : []),
      ...(p.until ? [m.until({ when: endText(p.until) })] : []),
    ].join(" · ");
</script>

{#snippet row(p: Person, from?: { text: string; href?: string | undefined })}
  <li>
    <div class="al-who">
      <strong>{called(p.who)}</strong>
      <span class="muted">
        {#if from?.href}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- built by addressOf -->
          <a href={from.href}>{from.text}</a>
        {:else if from}{from.text}{/if}
        {#if from && notes(p) !== ""}·{/if}
        {notes(p)}
      </span>
    </div>
    <span class="muted">{p.level ? levelWord(p.level) : m.levelNone()}</span>
  </li>
{/snippet}

<section class="stack" aria-labelledby="{id}-p">
  <h3 id="{id}-p">{m.people()}</h3>
  {#if grants.isPending}
    <Loading lines={3} />
  {:else if grants.isError}
    <ErrorState read error={grants.error} onRetry={() => grants.refetch()} />
  {:else}
    <ul class="al-people" aria-labelledby="{id}-p">
      {#if owner}
        <li>
          <div class="al-who">
            <strong>{called(owner)}</strong>
            {#if owner.kind !== "person"}<span class="muted">{kindWord(owner.kind)}</span>{/if}
          </div>
          <span class="muted">{m.owner()}</span>
        </li>
      {/if}
      {#each people.slice(0, most) as p (p.who.id)}{@render row(p)}{/each}
    </ul>
    {#if people.length > most}
      <div><button type="button" class="k-btn k-btn--sm" onclick={() => (most += PAGE)}>{m.listMore()}</button></div>
    {/if}
    {#if people.length === 0}<p class="muted">{m.peopleNone()}</p>{/if}
    {#if elsewhere.length > 0}
      <h4 id="{id}-e">{m.otherAccess()}</h4>
      <ul class="al-people" aria-labelledby="{id}-e">
        {#each elsewhere as p (`${p.who.id} ${JSON.stringify(p.from)}`)}{@render row(p, origin(p.from))}{/each}
      </ul>
    {/if}
  {/if}
</section>

<style>
  .al-people {
    display: grid;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .al-people li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    padding-block: var(--space-2);
    border-block-end: 1px solid var(--border);
  }
  .al-who {
    display: grid;
    flex: 1 1 12rem;
    min-width: 0;
    overflow-wrap: anywhere;
  }
</style>
