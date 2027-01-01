<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization on one screen, `/org`: what needs an admin first, then its people, sign-in, workspaces and
     administrators; a number or name with a page of its own links to it. A section the install does not have is left
     out, and the workspaces where there is only one. Without any workspace there is no settings overview, so the pages of
     the settings are listed here. Only an organization administrator gets here (the layout). -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/overview.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { stateTone, stateWord } from "#lib/org/model.ts";
  import { attentionText, editionWord, type Overview, OVERVIEW_WATCH, overviewQuery } from "#lib/org/overview.ts";
  import Pages from "#lib/settings/Pages.svelte";
  import { methodWord } from "#lib/signin/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import "#lib/org/overview.css";

  const overview = createQuery(() => overviewQuery());
  const id = $props.id();
  const forbidden = $derived(overview.error instanceof ApiError && overview.error.status === 403);
  const nf = $derived(new Intl.NumberFormat(locale()));
  const day = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));

  $effect(() => getLive()?.watch(OVERVIEW_WATCH));

  const lines = $derived(
    (overview.data?.attention ?? []).flatMap((a) => {
      const text = attentionText(a, overview.data?.system);
      return text === undefined ? [] : [{ kind: a.kind, text }];
    }),
  );

  type Administrator = Overview["administrators"]["items"][number];
  /** The administrator's page. */
  function pageOf(a: Administrator): string | undefined {
    if (a.kind === "person") return resolve("/(app)/org/people/[person]", { person: a.id });
    if (a.kind === "service_principal")
      return resolve("/(app)/org/service-principals/[service_principal]", { service_principal: a.id });
    if (a.kind === "agent") return resolve("/(app)/org/agents/[agent]", { agent: a.id });
    if (a.kind === "team") return resolve("/(app)/org/teams/[team]", { team: a.id });
    return undefined; // a kind this console does not know yet
  }
</script>

<svelte:head>
  <title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro()}</p>
    </div>
  </div>
  {#if overview.isPending}
    <Loading lines={6} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if !overview.data}
    <ErrorState read error={overview.error} onRetry={() => overview.refetch()} />
  {:else}
    {@const o = overview.data}
    <div class="stack">
      <section class="k-panel" aria-labelledby="{id}-attention">
        <div class="k-panel-head"><h2 id="{id}-attention">{m.attention()}</h2></div>
        <div class="k-panel-body">
          {#if lines.length === 0}
            <p>{m.attentionNone()}</p>
          {:else}
            <ul class="ov-list">
              {#each lines as line (line.kind)}
                <li class="ov-note">
                  <Icon name="warn" />
                  <div>
                    <span>{line.text}</span>
                    {#if line.kind === "system"}
                      <a href={resolve("/(app)/org/system")}>{m.openSystem()}</a>
                    {:else}
                      <a href={resolve("/(app)/org/people")}>{m.openPeople()}</a>
                    {/if}
                  </div>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      </section>

      <section class="ov-people" aria-labelledby="{id}-people">
        <h2 id="{id}-people">{m.people()}</h2>
        <dl class="k-stats">
          <div>
            <dt>{m.active()}</dt>
            <dd><a href={resolve("/(app)/org/people")}>{nf.format(o.people.active)}</a></dd>
          </div>
          <div>
            <dt>{m.invited()}</dt>
            <dd><a href={resolve("/(app)/org/people")}>{nf.format(o.people.invited)}</a></dd>
          </div>
          <div>
            <dt>{m.deactivated()}</dt>
            <dd><a href={resolve("/(app)/org/people")}>{nf.format(o.people.deactivated)}</a></dd>
          </div>
          <div>
            <dt>{m.teams()}</dt>
            <dd><a href={resolve("/(app)/org/teams")}>{nf.format(o.people.teams)}</a></dd>
          </div>
          <div>
            <dt>{m.servicePrincipals()}</dt>
            <dd><a href={resolve("/(app)/org/service-principals")}>{nf.format(o.people.service_principals)}</a></dd>
          </div>
          <div>
            <dt>{m.tokens()}</dt>
            <dd>{nf.format(o.people.active_tokens)}</dd>
          </div>
        </dl>
      </section>

      <div class="ov-grid">
        <section class="k-panel" aria-labelledby="{id}-org">
          <div class="k-panel-head"><h2 id="{id}-org">{m.organization()}</h2></div>
          <div class="k-panel-body">
            <dl class="ov-facts">
              <dt>{m.name()}</dt>
              <dd><a href={resolve("/(app)/org/settings")}>{o.organization.name}</a></dd>
              <dt>{m.edition()}</dt>
              <dd>{editionWord(o.organization.edition)}</dd>
              <dt>{m.version()}</dt>
              <dd>{o.organization.version}</dd>
              <dt>{m.created()}</dt>
              <dd>
                <time datetime={o.organization.created_at}>{day.format(new Date(o.organization.created_at))}</time>
              </dd>
            </dl>
          </div>
        </section>

        <section class="k-panel" aria-labelledby="{id}-sign-in">
          <div class="k-panel-head"><h2 id="{id}-sign-in">{m.signIn()}</h2></div>
          <div class="k-panel-body">
            <dl class="ov-facts">
              <dt>{m.method()}</dt>
              <dd><a href={resolve("/(app)/org/sign-in")}>{methodWord(o.sign_in.methods)}</a></dd>
              <dt>{m.providers()}</dt>
              <dd>
                {#if o.sign_in.oidc_providers.length === 0}
                  {m.providersNone()}
                {:else}
                  <ul class="ov-list">
                    <!-- Two providers may have the same name, so the place in the list is the key. -->
                    {#each o.sign_in.oidc_providers as p, i (i)}
                      <li>
                        {p.name}
                        {#if !p.enabled}<span class="k-badge k-badge--nodot">{m.providerOff()}</span>{/if}
                      </li>
                    {/each}
                    {#if o.sign_in.oidc_providers_total > o.sign_in.oidc_providers.length}
                      <li>{m.more({ count: o.sign_in.oidc_providers_total - o.sign_in.oidc_providers.length })}</li>
                    {/if}
                  </ul>
                {/if}
              </dd>
            </dl>
          </div>
        </section>

        {#if severalWorkspaces()}
          <section class="k-panel" aria-labelledby="{id}-workspaces">
            <div class="k-panel-head">
              <h2 id="{id}-workspaces">{m.workspaces()}</h2>
              <a href={resolve("/(app)/org/workspaces")} aria-labelledby="{id}-workspaces {id}-workspaces-n">
                <span id="{id}-workspaces-n">{nf.format(o.workspaces.total)}</span>
              </a>
            </div>
            <div class="k-panel-body">
              {#if o.workspaces.items.length === 0}
                <p>{m.workspacesNone()}</p>
              {:else}
                <ul class="ov-list">
                  {#each o.workspaces.items as w (w.id)}
                    <li>
                      <a href={resolve("/(app)/org/workspaces/[ws]", { ws: w.id })}>{w.name}</a>
                      <span class="k-badge {stateTone(w.state)}">{stateWord(w.state)}</span>
                    </li>
                  {/each}
                  {#if o.workspaces.total > o.workspaces.items.length}
                    <li>{m.more({ count: o.workspaces.total - o.workspaces.items.length })}</li>
                  {/if}
                </ul>
              {/if}
            </div>
          </section>
        {/if}

        <section class="k-panel" aria-labelledby="{id}-administrators">
          <div class="k-panel-head">
            <h2 id="{id}-administrators">{m.administrators()}</h2>
            <span>{nf.format(o.administrators.total)}</span>
          </div>
          <div class="k-panel-body">
            {#if o.administrators.items.length === 0}
              <p>{m.administratorsNone()}</p>
            {:else}
              <ul class="ov-list">
                {#each o.administrators.items as a (a.id)}
                  {@const href = pageOf(a)}
                  <li>
                    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `pageOf` resolves it -->
                    {#if href}<a {href}>{a.name ?? a.id}</a>{:else}{a.name ?? a.id}{/if}
                  </li>
                {/each}
                {#if o.administrators.total > o.administrators.items.length}
                  <li>{m.more({ count: o.administrators.total - o.administrators.items.length })}</li>
                {/if}
              </ul>
            {/if}
          </div>
        </section>
      </div>
      {#if o.workspaces.total === 0}
        <Pages settings={{ ws: undefined, ids: undefined, org: true, several: true }} />
      {/if}
    </div>
  {/if}
</div>
