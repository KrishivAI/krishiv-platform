<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One alert: what it says now, since when, when it tells and how often it looks. "See the rows" opens the text of the
     query as the alert holds it. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { readAlert, type Condition } from "#lib/alerts/document.ts";
  import { alertQuery, liveAlertQuery, queryVersionQuery } from "#lib/alerts/queries.ts";
  import { readQuery } from "#lib/alerts/query.ts";
  import { alertView } from "#lib/alerts/state.ts";
  import { everyText } from "#lib/alerts/text.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { savedQueryQuery } from "#lib/dashboards/edit-queries.ts";
  import { forget } from "#lib/forget.ts";
  import { capital } from "#lib/format.ts";
  import { title } from "#lib/i18n/gen/activity.ts";
  import * as m from "#lib/i18n/gen/activity-details.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { atText } from "#lib/jobs/when.ts";
  import { encodePath, openText } from "#lib/queries/again.ts";
  import { sameSession } from "#lib/person.ts";
  import { may } from "#lib/rights.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Details from "#lib/frame/RowDetails.svelte";
  import { alertName, whatHolds } from "./rows.ts";

  let { ws, id, phone, list, close }: { ws: string; id: string; phone: boolean; list: string; close: () => void } =
    $props();

  const client = useQueryClient();
  /** With a capital letter, but not where the first word is a column's name. */
  function tellWhen(c: Condition | null): string {
    const what = whatHolds(c, locale()) ?? "";
    return c?.type === "threshold" && c.reduce === "first" ? what : capital(what, locale());
  }
  const alert = createQuery(() => ({ ...liveAlertQuery(ws, id), retry: false }));
  // It may be read no longer: then what was read before is not shown either.
  const gone = $derived(alert.error instanceof ApiError && alert.error.status === 404);
  $effect(() => {
    if (gone) forget(client, alertQuery(ws, id).queryKey);
  });
  const a = $derived(gone ? undefined : alert.data);
  const doc = $derived(a && readAlert(a.document));
  /** The alert has the query's name only. After a change of the query, the name may be another query's. */
  const asIs = $derived(a !== undefined && !a.query_changed);
  const facts = $derived(
    a && doc
      ? (
          [
            [m.now(), alertView(a).word],
            [m.since(), atText(a.state_since, Date.now(), locale())],
            [m.tellWhen(), tellWhen(doc.condition)],
            [m.checks(), everyText(doc.everyMinutes)],
            [m.tells(), m.tellsNobody()],
          ] as const
        )
          .filter((f) => f[1] !== "")
          .map(([label, value]) => [label, label === m.tellWhen() ? value : capital(value, locale())] as const)
      : [],
  );
  class Changed extends Error {}
  const rows = createMutation(() => ({
    mutationFn: async (o: { query: string; version: number }) => {
      const mine = sameSession();
      // The alert names its query; the server reads a version by the query's id.
      const { id: query } = await client.fetchQuery({ ...savedQueryQuery(ws, o.query), staleTime: 0 });
      // Asked after the name was looked up: a change before that lookup shows here, so the id is the alert's query.
      // A read already under way may have begun before it, and would be taken for this one.
      const { queryKey, queryFn } = alertQuery(ws, id);
      await client.cancelQueries({ queryKey, exact: true });
      const now = await client.fetchQuery({ queryKey, queryFn, staleTime: 0 });
      const same = now.saved_query_version === o.version && readAlert(now.document).query === o.query;
      if (now.query_changed || !same) throw new Changed();
      const version = await client.fetchQuery(queryVersionQuery(ws, query, o.version));
      return openText(ws, `${readQuery(version.document).sql}\n`, mine);
    },
    onSuccess: (path: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) })),
  }));
</script>

{#snippet actions()}
  {#if a && may(a, "WRITE")}
    <a class="k-btn" href={resolve("/(app)/w/[ws]/alerts/[alert]/edit", { ws, alert: id })}>{m.change()}</a>
  {/if}
  {#if a && asIs && doc?.query}
    {@const of = { query: doc.query, version: a.saved_query_version }}
    <button
      class={["k-btn", phone && "k-btn--primary"]}
      type="button"
      disabled={rows.isPending}
      onclick={() => rows.mutate(of)}
    >
      {m.seeRows()}
    </button>
  {/if}
{/snippet}

<Details
  back={title()}
  label={m.alert()}
  title={a ? alertName(a) : m.alert()}
  {phone}
  {list}
  {close}
  actions={a && ((asIs && doc?.query) || may(a, "WRITE")) ? actions : undefined}
>
  {#if a}
    {#if !phone}<p><strong>{alertName(a)}</strong></p>{/if}
    <dl class="rd-set">
      {#each facts as [label, value] (label)}<div>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>{/each}
    </dl>
    {#if rows.isError}<ErrorState
        error={rows.error}
        title={m.openFailed()}
        hint={rows.error instanceof Changed ? m.queryChanged() : undefined}
      />{/if}
    <p><a href={resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: id })}>{m.alertPage()}</a></p>
  {:else if gone}
    <Empty title={m.gone()} body={m.goneBody()} />
  {:else if alert.isError}
    <ErrorState read error={alert.error} onRetry={() => void alert.refetch()} />
  {:else}
    <Loading lines={4} />
  {/if}
</Details>
