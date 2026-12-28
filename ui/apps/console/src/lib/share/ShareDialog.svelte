<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Share dialog of one object: add people with a level, change or remove the access given here, see what comes from
     a parent or a role, and copy the link. A change shows at once and is read back when its calls are done; one that
     fails goes back to what the server says. -->
<script lang="ts">
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { onMount } from "svelte";
  import { endText } from "#lib/access/ends.ts";
  import { kindWord } from "#lib/access/members.ts";
  import { roleWord } from "#lib/access/model.ts";
  import { nameOf } from "#lib/access/name.ts";
  import { grantsQuery } from "#lib/access/objects.ts";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/share.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import AddPeople from "./AddPeople.svelte";
  import CopyLink from "./CopyLink.svelte";
  import { agentLevels, kindOf, levelsOf, type Level } from "./levels.ts";
  import ParentShare from "./ParentShare.svelte";
  import { parentsQuery } from "./parents.ts";
  import { direct, inherited, type Inherited, type Person } from "./people.ts";
  import { kindName, levelText, levelWord, pageOf } from "./words.ts";
  import { setLevel } from "./write.ts";

  let { ws, object, name, onclose }: { ws: string; object: string; name: string; onclose: () => void } = $props();
  const id = $props.id();
  const client = useQueryClient();
  const kind = $derived(kindOf(object));
  const PAGE = 50;

  let dialog: HTMLDialogElement | undefined = $state();
  onMount(() => dialog?.showModal());

  const me = createQuery(() => meQuery());
  const grants = createQuery(() => grantsQuery(ws, object, ""));
  const parents = createQuery(() => parentsQuery(client, ws, kind, name));
  const refresh = () => client.invalidateQueries({ queryKey: keys.grantAll(ws) });

  // A grant that ends while the dialog is open leaves the list within half a minute.
  let clock = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (clock = Date.now()), 30_000);
    return () => clearInterval(timer);
  });
  const now = $derived(Math.max(clock, grants.dataUpdatedAt));
  const owner = $derived(grants.data?.owner);
  const people = $derived(direct(object, grants.data?.items ?? [], owner?.id, now));
  const elsewhere = $derived(inherited(object, grants.data?.items ?? [], now));
  const taken = $derived([...(owner ? [owner.id] : []), ...people.map((p) => p.who.id)]);

  /** The changes under way, by person: the level asked for, or `null` for none. */
  let pending = $state<Record<string, Level | null>>({});
  let said = $state("");
  let trouble = $state.raw<{ error: unknown; name: string } | undefined>();
  let heading: HTMLElement | undefined = $state();

  async function change(p: Person, level: Level | null) {
    const who = p.who.id;
    const plain = nameOf(p.who);
    pending[who] = level;
    said = "";
    trouble = undefined;
    if (level === null) heading?.focus();
    try {
      await setLevel(client, ws, object, who, level ?? undefined);
      said = level === null ? m.removed({ name: plain }) : m.changed({ name: plain, level: levelWord(level) });
    } catch (error) {
      trouble = { error, name: plain };
    }
    await refresh();
    delete pending[who];
  }

  // Lowering oneself from "Can manage" is the one change that cannot be taken back here.
  let asking = $state(false);
  let asked = $state.raw<{ person: Person; level: Level | null } | undefined>();
  function ask(person: Person, level: Level | null) {
    if (person.who.id === me.data?.id && person.level === "manage") {
      asked = { person, level };
      asking = true;
    } else void change(person, level);
  }

  let filter = $state("");
  let at = $state(0);
  const shown = $derived.by(() => {
    const f = filter.trim().toLowerCase();
    return people.filter((p) => pending[p.who.id] !== null && (f === "" || nameOf(p.who).toLowerCase().includes(f)));
  });
  const start = $derived(Math.min(at, Math.max(0, Math.ceil(shown.length / PAGE) - 1)) * PAGE);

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
  /** A person's name, with "(you)" behind the caller's own. */
  const called = (p: { id: string; name?: string | undefined }) =>
    p.id === me.data?.id ? `${nameOf(p)} ${m.you()}` : nameOf(p);
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
</script>

{#snippet who(p: { id: string; name?: string | undefined; kind: string }, notes: string[])}
  <div class="sh-who">
    <strong>
      {called(p)}
    </strong>
    <span class="muted">{[...(p.kind === "person" ? [] : [kindWord(p.kind)]), ...notes].join(" · ")}</span>
  </div>
{/snippet}

<dialog
  bind:this={dialog}
  class="k-dialog sh-dialog"
  aria-labelledby="{id}-h"
  onclose={() => {
    if (!dialog?.open) onclose();
  }}
>
  <header><h2 id="{id}-h">{m.title({ name })}</h2></header>
  <div class="body stack">
    <AddPeople {ws} {object} {taken} {refresh} />

    <section class="stack" aria-labelledby="{id}-p">
      <h3 id="{id}-p" tabindex="-1" bind:this={heading}>{m.people()}</h3>
      {#if trouble}
        <ErrorState
          error={trouble.error}
          title={m.changeFailed({ name: trouble.name, reason: reason(trouble.error) })}
        />
      {/if}
      <p class="sr-only" role="status">{said}</p>
      {#if grants.isError}
        <ErrorState read error={grants.error} onRetry={() => grants.refetch()} />
      {/if}
      {#if grants.isPending}
        <Loading lines={3} />
      {:else if grants.data}
        {#each grants.data.warnings as w (`${w.code} ${w.grantee.id}`)}
          {#if w.code === "parent_not_visible"}
            <ParentShare {ws} {object} who={w.grantee} parents={parents.data} {refresh} />
          {:else}
            <div class="k-callout k-callout--plain">
              <Icon name="info" />
              <p>
                {w.code === "already_inherited"
                  ? m.warnInherited({ name: nameOf(w.grantee) })
                  : m.warnOther({ name: nameOf(w.grantee), code: w.code })}
              </p>
            </div>
          {/if}
        {/each}
        {#if people.length > PAGE}
          <input
            class="k-input"
            type="search"
            aria-label={m.peopleSearch()}
            placeholder={m.peopleSearch()}
            bind:value={filter}
            oninput={() => (at = 0)}
          />
        {/if}
        <ul class="sh-people">
          {#if owner && filter.trim() === ""}
            <li>
              {@render who(owner, [])}
              <span class="muted">{m.owner()}</span>
            </li>
          {/if}
          {#each shown.slice(start, start + PAGE) as p (p.who.id)}
            {@const plain = nameOf(p.who)}
            {@const busy = p.who.id in pending}
            {@const level = pending[p.who.id] ?? p.level}
            {@const allowed = p.who.kind === "agent" ? agentLevels(kind) : levelsOf(kind)}
            <li aria-busy={busy}>
              {@render who(p.who, [
                ...(p.level === undefined && p.verbs.length > 0 ? [m.verbs({ verbs: p.verbs.join(", ") })] : []),
                ...(p.creates.length > 0 ? [m.creates({ kinds: p.creates.map(kindName).join(", ") })] : []),
                ...(p.until ? [m.until({ when: endText(p.until) })] : []),
              ])}
              <span class="k-select-wrap">
                <select
                  class="k-select"
                  aria-label={m.levelFor({ name: plain })}
                  value={level ?? ""}
                  disabled={busy}
                  onchange={(e) => {
                    const to = e.currentTarget.value as Level;
                    // The list shows what is held or on its way; this puts it back when the question is answered no.
                    e.currentTarget.value = level ?? "";
                    ask(p, to);
                  }}
                >
                  {#if level === undefined}<option value="" disabled>{m.levelNone()}</option>{/if}
                  {#each levelsOf(kind) as l (l)}
                    <option value={l} disabled={!allowed.includes(l)}>{levelWord(l)}</option>
                  {/each}
                </select><Icon name="cd" small />
              </span>
              <button
                type="button"
                class="k-btn k-btn--sm k-btn--ghost"
                aria-label={m.removeWho({ name: plain })}
                disabled={busy}
                onclick={() => ask(p, null)}
              >
                {m.remove()}
              </button>
            </li>
          {/each}
        </ul>
        {#if people.length === 0}<p class="muted">{m.peopleNone()}</p>{/if}
        {#if filter.trim() !== "" && shown.length === 0}<p class="muted">{m.peopleNoMatch()}</p>{/if}
        {#if shown.length > PAGE}
          <div class="row">
            <span class="muted">
              {m.peoplePage({
                from: start + 1,
                to: Math.min(start + PAGE, shown.length),
                total: shown.length,
              })}
            </span>
            <button
              type="button"
              class="k-btn k-btn--sm"
              disabled={start === 0}
              onclick={() => (at = start / PAGE - 1)}
            >
              {m.previous()}
            </button>
            <button
              type="button"
              class="k-btn k-btn--sm"
              disabled={start + PAGE >= shown.length}
              onclick={() => (at = start / PAGE + 1)}
            >
              {m.next()}
            </button>
          </div>
        {/if}
        {#if elsewhere.length > 0}
          <h4 id="{id}-e">{m.otherAccess()}</h4>
          <ul class="sh-people" aria-labelledby="{id}-e">
            {#each elsewhere as p (`${p.who.id} ${JSON.stringify(p.from)}`)}
              {@const from = origin(p.from)}
              <li>
                <div class="sh-who">
                  <strong>
                    {called(p.who)}
                  </strong>
                  <span class="muted">
                    {#if from.href}
                      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- built by addressOf -->
                      <a href={from.href}>{from.text}</a>
                    {:else}{from.text}{/if}
                    {#if p.until}· {m.until({ when: endText(p.until) })}{/if}
                  </span>
                </div>
                <span class="muted">
                  {p.level ? levelWord(p.level) : [...p.verbs, ...p.creates.map(kindName)].join(", ")}
                </span>
              </li>
            {/each}
          </ul>
        {/if}
      {/if}
    </section>

    <section class="stack" aria-labelledby="{id}-l">
      <h3 id="{id}-l">{m.link()}</h3>
      <p class="muted">{m.linkBody()}</p>
      <div class="stack"><div><CopyLink /></div></div>
    </section>

    <details>
      <summary>{m.levels()}</summary>
      <dl class="sh-levels">
        {#each levelsOf(kind) as l (l)}
          <dt>{levelWord(l)}</dt>
          <dd>{levelText(kind, l)}</dd>
        {/each}
      </dl>
    </details>
  </div>
  <footer><button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.done()}</button></footer>
</dialog>

<Confirm
  bind:open={asking}
  title={m.selfTitle()}
  action={m.selfAction()}
  danger
  onconfirm={() => {
    asking = false;
    if (asked) void change(asked.person, asked.level);
  }}
>
  <p>{m.selfBody({ name })}</p>
</Confirm>

<style>
  .sh-dialog {
    width: min(640px, 100%);
  }
  .sh-people {
    display: grid;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .sh-people li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    padding-block: var(--space-2);
    border-block-end: 1px solid var(--border);
  }
  .sh-who {
    display: grid;
    flex: 1 1 12rem;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .sh-levels {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: var(--space-1) var(--space-3);
    margin-block: var(--space-2) 0;
  }
  .sh-levels dd {
    margin: 0;
  }
  .sh-dialog :global(.sh-choices) {
    display: grid;
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
    max-height: 14rem;
    overflow: auto;
    overflow-wrap: anywhere;
  }
</style>
