<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One alert: what it says now, since when, when it tells and how often it looks. "See the rows" opens the text of the
     query as the alert holds it. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { readAlert } from "#lib/alerts/document.ts";
  import { liveAlertQuery, queryVersionQuery } from "#lib/alerts/queries.ts";
  import { readQuery } from "#lib/alerts/query.ts";
  import { alertView } from "#lib/alerts/state.ts";
  import { everyText } from "#lib/alerts/text.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { savedQueryQuery } from "#lib/dashboards/edit-queries.ts";
  import { capital } from "#lib/format.ts";
  import { title } from "#lib/i18n/gen/activity.ts";
  import * as m from "#lib/i18n/gen/activity-details.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { atText } from "#lib/jobs/when.ts";
  import { encodePath, openText } from "#lib/queries/again.ts";
  import { may } from "#lib/rights.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Details from "#lib/frame/RowDetails.svelte";
  import { alertName, whatHolds } from "./rows.ts";

  let { ws, id, phone, list, close }: { ws: string; id: string; phone: boolean; list: string; close: () => void } =
    $props();

  const client = useQueryClient();
  const alert = createQuery(() => ({ ...liveAlertQuery(ws, id), retry: false }));
  const a = $derived(alert.data);
  const doc = $derived(a && readAlert(a.document));
  const facts = $derived(
    a && doc
      ? (
          [
            [m.now(), alertView(a).word],
            [m.since(), atText(a.state_since, Date.now(), locale())],
            [m.tellWhen(), whatHolds(doc.condition, locale()) ?? ""],
            [m.checks(), everyText(doc.everyMinutes)],
            [m.tells(), m.tellsNobody()],
          ] as const
        )
          .filter((f) => f[1] !== "")
          .map(([label, value]) => [label, capital(value, locale())] as const)
      : [],
  );
  const rows = createMutation(() => ({
    mutationFn: async (o: { query: string; version: number }) => {
      // The alert names its query; the server reads a version by the query's id.
      const { id: query } = await client.fetchQuery(savedQueryQuery(ws, o.query));
      const version = await client.fetchQuery(queryVersionQuery(ws, query, o.version));
      return openText(ws, `${readQuery(version.document).sql}\n`);
    },
    onSuccess: (path: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) })),
  }));
  const gone = $derived(alert.error instanceof ApiError && alert.error.status === 404);
</script>

{#snippet actions()}
  {#if a && may(a, "WRITE")}
    <a class="k-btn" href={resolve("/(app)/w/[ws]/alerts/[alert]/edit", { ws, alert: id })}>{m.change()}</a>
  {/if}
  {#if a && doc?.query}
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
  actions={a && (doc?.query || may(a, "WRITE")) ? actions : undefined}
>
  {#if a}
    {#if !phone}<p><strong>{alertName(a)}</strong></p>{/if}
    <dl class="rd-set">
      {#each facts as [label, value] (label)}<div>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>{/each}
    </dl>
    {#if rows.isError}<ErrorState error={rows.error} title={m.openFailed()} />{/if}
    <p><a href={resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: id })}>{m.alertPage()}</a></p>
  {:else if gone}
    <Empty title={m.gone()} body={m.goneBody()} />
  {:else if alert.isError}
    <ErrorState read error={alert.error} onRetry={() => void alert.refetch()} />
  {:else}
    <Loading lines={4} />
  {/if}
</Details>
