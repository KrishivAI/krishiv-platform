<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One audit record, from the row already read (reading it again would leave one more record): at the right of the log,
     and as a page of its own on a phone. What the server withholds (the chain, the program of another person) is left
     out, never shown as empty. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/audit.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { jsonText, objectName, outcomeText, partyName, programText, timeText, valueText } from "./model.ts";
  import type { AuditEntry } from "./model.ts";
  import { heading, reasonOf, sentence, whatOf, whoOf } from "./sentence.ts";

  let {
    entry: e,
    names,
    when,
    person,
  }: {
    entry: AuditEntry;
    /** Today's names of people and teams, by id. */
    names: ReadonlyMap<string, string>;
    /** "Today at 09:00:07" */
    when: string;
    /** The page of who did it, if there is one the reader may open. */
    person?: string | undefined;
  } = $props();

  const given = (all: [string, string | null | undefined][]) => all.filter((f): f is [string, string] => Boolean(f[1]));

  const facts = $derived.by(() => {
    const reason = e.outcome === "allowed" ? "" : reasonOf(e);
    const count = e.repeat_count ?? 1;
    const from = [e.client_ip, e.user_agent && programText(e.user_agent)].filter(Boolean).join(", ");
    return given([
      [m.through(), e.actor && partyName(e.actor)],
      [m.when(), when],
      [m.what(), whatOf(e, names)],
      [m.result(), reason ? m.withReason({ result: heading(e), reason }) : heading(e)],
      [m.repeated(), count > 1 ? m.times({ count }) : ""],
      [m.whence(), from],
    ]);
  });
  const support = $derived(
    given([
      [m.recordId(), e.id],
      [m.support(), e.support_id],
      [m.time(), timeText(e.at, locale(), true)],
      [m.csvAction(), e.action],
      [m.outcome(), outcomeText(e.outcome)],
      [m.person(), e.principal?.id],
      [m.agent(), e.actor?.id],
      [m.onBehalfOf(), e.on_behalf_of],
      [m.object(), e.object && [e.object.kind, objectName(e, names), e.object.id].filter(Boolean).join(" · ")],
      [m.privilege(), e.privilege],
      [m.reason(), e.reason_class],
      [m.source(), e.source === "engine" ? m.sourceEngine() : m.platform()],
      [m.client(), e.client],
      [m.userAgent(), e.user_agent],
      [m.token(), e.token_id],
      [m.compute(), e.compute_id],
      [m.query(), e.query_id],
    ]),
  );
  const chain = $derived(jsonText(e.chain));
  const details = $derived(jsonText(e.details));
</script>

<div class="au-record">
  <p class="au-said" tabindex="-1" {@attach (el) => el.focus({ preventScroll: true })}>{sentence(e, names)}</p>
  <dl class="au-facts">
    <div>
      <dt>{m.who()}</dt>
      <dd>
        {#if person}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it -->
          <a href={person}>{whoOf(e)}</a>
        {:else}{whoOf(e)}{/if}
      </dd>
    </div>
    {#each facts as [name, value] (name)}<div>
        <dt>{name}</dt>
        <dd>{value}</dd>
      </div>{/each}
  </dl>
  {#if e.changes.length > 0}
    <h3>{m.changes()}</h3>
    <dl class="au-changes">
      {#each e.changes as c (c.field)}
        <dt>{c.field}</dt>
        <dd>
          <span class="muted">{m.changeFrom()}</span>
          <span>{valueText(c.from)}</span>
          <span class="muted">{m.changeTo()}</span>
          <span>{valueText(c.to)}</span>
        </dd>
      {/each}
    </dl>
  {/if}
  <details>
    <summary>{m.forSupport()}</summary>
    <dl class="au-support">
      {#each support as [name, value] (name)}<dt>{name}</dt>
        <dd>{value}</dd>{/each}
    </dl>
    {#if chain}
      <h3>{m.chain()}</h3>
      <pre class="au-json">{chain}</pre>
    {/if}
    {#if details}
      <h3>{m.details()}</h3>
      <pre class="au-json">{details}</pre>
    {/if}
  </details>
</div>
