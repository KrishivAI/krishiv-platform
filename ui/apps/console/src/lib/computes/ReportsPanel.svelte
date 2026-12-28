<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a registered compute reports of its own queries, for those who manage it: the address and what arrived, and
     its tokens with New and Revoke (asks once). A new token's text is kept nowhere but here while it is shown: mount
     this in a `key` block on the compute. -->
<script lang="ts">
  import "#lib/tokens/tokens.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { computeReportsQuery } from "#lib/computes/reports.ts";
  import { dataBytes } from "#lib/format.ts";
  import * as rm from "#lib/i18n/gen/computes-reports.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  type Token = components["schemas"]["ReportToken"];
  type Created = components["schemas"]["CreatedReportToken"];

  let { ws, compute }: { ws: string; compute: string } = $props();

  const reports = createQuery(() => computeReportsQuery(ws, compute));
  const client = useQueryClient();
  const settled = () => client.invalidateQueries({ queryKey: computeReportsQuery(ws, compute).queryKey });
  const nf = $derived(new Intl.NumberFormat(locale()));
  const dateTime = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  const when = (at: string) => dateTime.format(new Date(at));

  let created = $state<Created | undefined>();
  let copied = $state(false);
  let newButton = $state<HTMLButtonElement | undefined>();
  let secretInput = $state<HTMLInputElement | undefined>();
  let revoking = $state<Token | undefined>();
  let revokeOpen = $state(false);

  const create = createMutation(() => ({
    ...SECRET,
    mutationFn: async () =>
      body(
        await api.POST("/api/v1/w/{ws}/computes/{compute}/report-tokens", {
          params: { path: { ws, compute } },
          body: {},
        }),
      ),
    onMutate: () => revoke.reset(),
    onSuccess: (answer: Created) => {
      created = answer;
      // The secret is now only in `created`, which Done empties.
      create.reset();
      copied = false;
      // New is disabled now, so the focus goes to the text to copy.
      void tick().then(() => secretInput?.focus());
    },
    onSettled: settled,
  }));

  const revoke = createMutation(() => ({
    mutationFn: async (t: Token) => {
      // A 204: there is no body to read, and a refusal throws.
      await api.DELETE("/api/v1/w/{ws}/computes/{compute}/report-tokens/{token}", {
        params: { path: { ws, compute, token: t.id } },
      });
    },
    onSuccess: (_: void, t: Token) => {
      if (created?.token.id === t.id) created = undefined;
    },
    onSettled: () => {
      revokeOpen = false;
      return settled();
    },
  }));

  /** Hides the secret for good, and gives the focus back to New. */
  async function done() {
    created = undefined;
    await tick();
    newButton?.focus();
  }

  async function copy() {
    if (!created) return;
    try {
      await navigator.clipboard.writeText(created.secret);
      copied = true;
    } catch {
      // No clipboard (an insecure origin, a denied permission): the secret is on the page to select by hand.
    }
  }
</script>

<section class="k-panel" aria-labelledby="reports-h">
  <div class="k-panel-head"><h2 id="reports-h">{rm.reportsTitle()}</h2></div>
  <div class="k-panel-body stack">
    <p>{rm.reportsBody()}</p>
    {#if reports.isPending}
      <Loading lines={3} />
    {:else if reports.isError}
      <ErrorState read error={reports.error} onRetry={() => reports.refetch()} />
    {:else}
      {@const r = reports.data.reports}
      <dl class="kv">
        <dt>{rm.reportsAddress()}</dt>
        <dd><code>{location.origin}{r.path}</code></dd>
        <dt>{rm.reportsLast()}</dt>
        <dd>{r.last_report_at ? when(r.last_report_at) : rm.reportsNever()}</dd>
        <dt>{rm.reportsToday()}</dt>
        <dd>{nf.format(r.taken_today)}</dd>
        <dt>{rm.reportsNotTaken()}</dt>
        <dd>{nf.format(r.not_taken_today)}</dd>
        <dt>{rm.reportsGaps()}</dt>
        <dd>{rm.reportsGapsLine({ count: r.gaps, size: dataBytes(r.lost_bytes, locale()) })}</dd>
      </dl>

      <div class="t-head">
        <h3>{rm.reportTokens()}</h3>
        <button
          bind:this={newButton}
          class="k-btn"
          disabled={create.isPending || created !== undefined}
          onclick={() => create.mutate()}
        >
          {create.isPending ? rm.reportTokenCreating() : rm.reportTokenNew()}
        </button>
      </div>
      {#if create.isError}<ErrorState error={create.error} title={rm.reportTokenCreateFailed()} />{/if}
      {#if revoke.isError}<ErrorState error={revoke.error} title={rm.reportTokenRevokeFailed()} />{/if}
      {#if revoke.isSuccess}
        <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{rm.reportTokenRevoked()}</div>
      {/if}
      {#if created}
        <div class="k-callout k-callout--ok t-secret" role="status">
          <Icon name="check" />
          <div class="stack">
            <p>{rm.reportTokenCreated()}</p>
            <div class="t-secret-row">
              <input
                bind:this={secretInput}
                class="k-input mono"
                readonly
                value={created.secret}
                aria-label={rm.reportTokenLabel()}
                onfocus={(e) => e.currentTarget.select()}
              />
              <button class="k-btn" onclick={copy}>
                <Icon name={copied ? "check" : "copy"} />{copied ? m.copied() : m.copy()}
              </button>
              <button class="k-btn k-btn--ghost" onclick={done}>{rm.reportTokenDone()}</button>
            </div>
          </div>
        </div>
      {/if}
      {#if reports.data.items.length === 0}
        <p class="muted">{rm.reportTokensNone()}</p>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={rm.reportTokens()}>
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th>{rm.reportTokenCreatedAt()}</th>
                <th>{rm.reportTokenLastUsed()}</th>
                <th>{rm.reportTokenExpires()}</th>
                <th><span class="sr-only">{rm.reportTokenActions()}</span></th>
              </tr>
            </thead>
            <tbody>
              {#each reports.data.items as t (t.id)}
                <tr>
                  <td class="lead" data-label={rm.reportTokenCreatedAt()}>{when(t.created_at)}</td>
                  <td data-label={rm.reportTokenLastUsed()}>
                    {t.last_used_at ? when(t.last_used_at) : rm.reportTokenUnused()}
                  </td>
                  <td data-label={rm.reportTokenExpires()}>
                    {#if !t.expires_at}
                      {rm.reportTokenNoEnd()}
                    {:else if Date.parse(t.expires_at) <= Date.now()}
                      <span class="k-badge k-badge--err">{rm.reportTokenExpired()}</span>
                    {:else}
                      {when(t.expires_at)}
                    {/if}
                  </td>
                  <td data-label={rm.reportTokenActions()}>
                    <button
                      class="k-btn k-btn--sm"
                      aria-label={rm.reportTokenRevokeName({ date: when(t.created_at) })}
                      disabled={revoke.isPending}
                      onclick={() => {
                        revoking = t;
                        revokeOpen = true;
                      }}
                    >
                      {rm.reportTokenRevoke()}
                    </button>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
      <p class="sub">{rm.reportTokensHelp()}</p>
    {/if}
  </div>
</section>

{#if revoking}
  {@const t = revoking}
  <Confirm
    bind:open={revokeOpen}
    title={rm.reportTokenRevokeTitle()}
    action={rm.reportTokenRevoke()}
    danger
    busy={revoke.isPending}
    onconfirm={() => revoke.mutate(t)}
  >
    <p>{rm.reportTokenRevokeBody({ date: when(t.created_at) })}</p>
  </Confirm>
{/if}
