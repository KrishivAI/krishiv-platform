<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One pipeline, `/w/{ws}/pipelines/{id}`: what it is, its versions and its settings. `?version=` opens one version. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { managedBy } from "#lib/pipelines/model.ts";
  import { pipelineQuery, pipelinesKey, restorePipeline, versionsQuery } from "#lib/pipelines/queries.ts";
  import Settings from "#lib/pipelines/Settings.svelte";
  import { principalText } from "#lib/pipelines/people.ts";
  import Versions from "#lib/pipelines/Versions.svelte";
  import VersionView from "#lib/pipelines/VersionView.svelte";
  import { startedText } from "#lib/queries/live.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { openTab, tabHref } from "#lib/ui/tabs.ts";
  import Tabs from "#lib/ui/Tabs.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.pipeline ?? "");
  const tabs = ["versions", "settings"] as const;
  const tab = $derived(openTab(page.url, tabs));
  const shown = $derived(page.url.searchParams.get("version"));

  const client = useQueryClient();
  const pipeline = createQuery(() => pipelineQuery(ws, id));
  const versions = createInfiniteQuery(() => versionsQuery(ws, id));
  const me = createQuery(() => meQuery());
  const p = $derived(pipeline.data);
  const missing = $derived(pipeline.error instanceof ApiError && pipeline.error.status === 404);
  const project = $derived(p ? managedBy(p) : undefined);
  const editable = $derived(p !== undefined && !p.deleted_at && project === undefined);
  const known = $derived(versions.data?.pages.flatMap((v) => v.items));
  const live = $derived(known?.find((v) => v.state === "live" || v.state === "diverged"));
  // "Not deployed yet" is only said when every version was read and none was ever with the engine.
  const never = $derived(
    known !== undefined && !versions.hasNextPage && known.every((v) => v.state === "saved" || v.state === "failed"),
  );

  const restore = createMutation(() => ({
    mutationFn: () => restorePipeline(ws, id),
    onSuccess: () => client.invalidateQueries({ queryKey: pipelinesKey(ws) }),
  }));

  let confirming = $state(false);
  let asked = $state(false);
  const now = Date.now();
  const time = (at: string) => startedText(at, now, locale());
  const list = $derived(resolve("/(app)/w/[ws]/pipelines", { ws }));
</script>

<svelte:head><title>{p?.name ?? l.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page k-page--wide">
  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="pipe">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]/pipelines", { ws })}>
          {m.backToList()}
        </a>{/snippet}
    </Empty>
  {:else if pipeline.isError && !p}
    <ErrorState error={pipeline.error} onRetry={() => void pipeline.refetch()} title={l.title()} />
  {:else if !p}
    <Loading lines={6} />
  {:else}
    <PageHead title={p.name} back={{ href: list, label: m.backToList() }}>
      {#snippet badge()}{#if project}<span class="k-badge">{m.managed()}</span>{/if}{/snippet}
      {#snippet actions()}
        {#if p.deleted_at}
          <button class="k-btn k-btn--primary" disabled={restore.isPending} onclick={() => restore.mutate()}>
            {l.restore()}
          </button>
        {:else if editable}
          <a
            class="k-btn k-btn--primary"
            href={resolve("/(app)/w/[ws]/pipelines/[pipeline]/edit", { ws, pipeline: id })}
          >
            {m.edit()}
          </a>
          <MoreMenu name={p.name}>
            {#snippet items(close: () => void)}
              <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with another tab -->
              <a role="menuitem" href={tabHref(page.url, "settings", "versions", ["version"])} onclick={close}>
                {m.rename()}
              </a>
              <button
                role="menuitem"
                class="danger"
                onclick={() => {
                  close();
                  confirming = asked = true;
                }}
              >
                {l.remove()}
              </button>
            {/snippet}
          </MoreMenu>
        {:else}
          <a class="k-btn" href={resolve("/(app)/w/[ws]/pipelines/[pipeline]/edit", { ws, pipeline: id })}>
            {l.openEditor()}
          </a>
        {/if}
      {/snippet}
    </PageHead>
    {#if p.description}<p class="pp-about">{p.description}</p>{/if}
    {#if p.deleted_at}<p role="status">{m.deletedOn({ time: time(p.deleted_at) })} {m.deleteBack()}</p>{/if}
    {#if restore.isError}<ErrorState error={restore.error} />{/if}
    {#if project}
      <p>
        {m.managedNote()} <a href={resolve("/(app)/w/[ws]/projects", { ws })}>{m.managedLink()}</a>
        <code>{project}</code>
      </p>
    {/if}
    <Facts
      items={[
        { label: m.factsOwner(), value: principalText(p.owner, me.data?.id) },
        { label: m.factsVersion(), value: String(p.current_version) },
        { label: m.factsChanged(), value: time(p.updated_at) },
        ...(live
          ? [{ label: m.factsLive(), value: String(live.number), help: m.factsLiveHelp() }]
          : never
            ? [{ label: m.factsLive(), value: m.notDeployed(), help: m.factsLiveHelp() }]
            : []),
      ]}
    />
    <Tabs
      label={m.viewsLabel()}
      tabs={[
        { id: "versions", label: m.tabVersions() },
        { id: "settings", label: m.tabSettings() },
      ]}
      current={tab}
      drops={["version"]}
    />
    {#if tab === "settings"}
      {#key p.id}
        <Settings {ws} pipeline={p} me={me.data?.id} {editable} ondelete={() => (confirming = asked = true)} />
      {/key}
    {:else if shown !== null}
      {#key shown}<VersionView {ws} pipeline={id} number={Number(shown)} {editable} />{/key}
    {:else}
      <Versions {ws} pipeline={id} me={me.data?.id} />
    {/if}
    {#if asked}
      {#await import("#lib/pipelines/DeletePipeline.svelte") then { default: DeletePipeline }}
        <DeletePipeline {ws} pipeline={p} bind:open={confirming} />
      {:catch error}
        <ErrorState {error} onRetry={() => location.reload()} />
      {/await}
    {/if}
  {/if}
</div>

<style>
  .pp-about {
    max-width: 72ch;
    margin-bottom: var(--space-4);
    color: var(--muted);
    overflow-wrap: anywhere;
  }
</style>
