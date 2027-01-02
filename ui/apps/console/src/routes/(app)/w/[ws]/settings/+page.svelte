<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Settings, `/w/{ws}/settings`: the pages about who gets in and what runs, each with one line on how it stands, and
     the two things many installations change, in place. Everyone sees the pages they may open; whoever has none reads
     "not found" (X8). -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { organizationQuery } from "#lib/frame/organization.ts";
  import { settingsPages } from "#lib/frame/settings-pages.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/settings-overview.ts";
  import * as s from "#lib/i18n/gen/settings.ts";
  import { MAIL_EVENTS, mailQuery } from "#lib/mail/query.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import { agentSettingsQuery } from "#lib/settings/agent-settings.ts";
  import { settingsQuery, textOf } from "#lib/settings/model.ts";
  import Pages from "#lib/settings/Pages.svelte";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const me = createQuery(meQuery);
  const caps = createQuery(() => capabilitiesQuery(ws));
  const admin = $derived(me.data?.organization_admin ?? false);
  // A server that does not serve the report (404) names nothing: every page is listed and answers for itself.
  const known = $derived(me.isSuccess && (caps.isSuccess || isNotServed(caps.error)));
  const settings = $derived({ ws, ids: caps.data?.menu, org: admin, several: severalWorkspaces() });
  const pages = $derived(settingsPages(settings));
  const any = $derived(pages.access.length + pages.running.length + pages.more.length > 0);
  const mayChange = $derived(known && pages.more.some((p) => p.id === "settings"));

  const organization = createQuery(() => ({ ...organizationQuery(), enabled: admin }));
  const values = createQuery(() => ({ ...settingsQuery(ws), enabled: mayChange }));
  const agents = createQuery(() => ({ ...agentSettingsQuery(ws), enabled: mayChange }));
  const computes = createQuery(() => ({ ...computesQuery(ws), enabled: mayChange }));
  const mail = createQuery(() => ({ ...mailQuery(), enabled: admin }));
  const mailLine = $derived.by(() => {
    if (mail.isError) return m.notRead();
    return mail.data === null ? m.mailNone() : mail.data?.host;
  });
  $effect(() =>
    getLive()?.watch([
      ...(admin ? ["organization.renamed", ...MAIL_EVENTS] : []),
      ...(mayChange ? ["workspace_setting.set"] : []),
    ]),
  );
  function named(id: string): string | undefined {
    if (id === "") return m.computeNone();
    const name = computes.data?.items.find((c) => c.id === id)?.name;
    return name ?? (computes.isPending ? undefined : s.computeGone({ compute: id }));
  }
  const compute = $derived.by(() => {
    if (values.isError) return m.notRead();
    if (!values.data) return undefined;
    return named(textOf("compute", values.data.compute.value));
  });
  const agentCompute = $derived.by(() => {
    if (agents.isError) return m.notRead();
    return agents.data && named(agents.data.default_mcp_compute ?? "");
  });

  const nameForm = () => import("#lib/settings/OrganizationName.svelte");
  const computeForm = () => import("#lib/settings/DefaultCompute.svelte");
  let nameAsked = $state(false);
  let nameOpen = $state(false);
  let computeAsked = $state(false);
  let computeOpen = $state(false);
  const agentForm = () => import("#lib/settings/AgentCompute.svelte");
  let agentAsked = $state(false);
  let agentOpen = $state(false);
</script>

<svelte:head>
  <title>{known && !any ? frame.notFoundTitle() : m.title()} · {frame.productName()}</title>
</svelte:head>

{#snippet nameEnd()}
  <button
    class="k-btn k-btn--ghost"
    type="button"
    aria-label={m.changeName()}
    onclick={() => (nameAsked = nameOpen = true)}
  >
    {m.change()}
  </button>
{/snippet}
{#snippet computeEnd()}
  <button
    class="k-btn k-btn--ghost"
    type="button"
    aria-label={m.changeCompute()}
    onclick={() => (computeAsked = computeOpen = true)}
  >
    {m.change()}
  </button>
{/snippet}
{#snippet agentEnd()}
  <button
    class="k-btn k-btn--ghost"
    type="button"
    aria-label={m.changeAgentCompute()}
    onclick={() => (agentAsked = agentOpen = true)}
  >
    {m.change()}
  </button>
{/snippet}
{#snippet first()}
  {#if admin || mayChange}
    <section class="k-part">
      <h2>{m.organization()}</h2>
      <ul class="k-list">
        {#if admin}
          <ListRow
            icon="home"
            name={m.name()}
            line={organization.data?.name ?? (organization.isError ? m.notRead() : undefined)}
            end={organization.data && nameEnd}
          />
        {/if}
        {#if mayChange}
          <ListRow icon="cpu" name={m.compute()} line={compute} end={values.data && computeEnd} />
          {#if !isNotServed(agents.error)}
            <ListRow icon="cpu" name={m.agentCompute()} line={agentCompute} end={agents.data && agentEnd} />
          {/if}
        {/if}
        {#if admin}
          <ListRow icon="mail" name={m.mail()} href={resolve("/(app)/org/mail")} line={mailLine} />
        {/if}
      </ul>
    </section>
  {/if}
{/snippet}

<div class="k-page">
  {#if known && !any}
    <div class="k-page-head"><h1>{frame.notFoundTitle()}</h1></div>
    <Empty title={frame.notFoundTitle()} body={frame.notFoundBody()} icon="sliders">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else}
    <PageHead title={m.title()} />
    {#if known}
      <Pages {settings} {first} inFirst={admin ? ["mail"] : []} />
    {:else if me.isError || caps.isError}
      <ErrorState
        read
        error={me.error ?? caps.error}
        onRetry={() => void Promise.all([me.refetch(), caps.refetch()])}
      />
    {:else}
      <Loading lines={5} />
    {/if}
  {/if}
</div>

{#if nameAsked}
  <Lazy load={nameForm}>
    {#snippet children(OrganizationName)}<OrganizationName bind:open={nameOpen} />{/snippet}
  </Lazy>
{/if}
{#if computeAsked}
  <Lazy load={computeForm}>
    {#snippet children(DefaultCompute)}<DefaultCompute bind:open={computeOpen} {ws} />{/snippet}
  </Lazy>
{/if}
{#if agentAsked}
  <Lazy load={agentForm}>
    {#snippet children(AgentCompute)}<AgentCompute bind:open={agentOpen} {ws} />{/snippet}
  </Lazy>
{/if}
