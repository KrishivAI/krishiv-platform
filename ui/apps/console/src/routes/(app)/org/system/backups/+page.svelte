<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The install's backups, `/org/system/backups`: the schedule, the backups made, "Back up now", and how to restore.
     A restore is a command to run on the host, never a button here: it replaces the database this page is served from.
     The schedule's answer does not say when backups were never set up; the server's refusal does, and an empty list
     shows the command. -->
<script lang="ts">
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import * as m from "#lib/i18n/gen/backups.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import BackupCommand from "#lib/org/BackupCommand.svelte";
  import BackupList from "#lib/org/BackupList.svelte";
  import BackupRefusal from "#lib/org/BackupRefusal.svelte";
  import BackupScheduleForm from "#lib/org/BackupScheduleForm.svelte";
  import { backupsQuery, restoreCommands, scheduleQuery, SET_UP_COMMAND, whenText } from "#lib/org/backups.ts";
  import "#lib/org/backups.css";
  import "#lib/settings/settings.css";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const client = useQueryClient();
  const id = $props.id();
  const schedule = createQuery(() => scheduleQuery());
  const list = createInfiniteQuery(() => backupsQuery());
  $effect(() => getLive()?.watch(["backup_schedule.update", "backup.create", "backup.finish", "backup.expire"]));

  const backups = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const newest = $derived(backups.find((b) => b.state === "complete"));
  const tab = $derived(page.url.searchParams.get("tab") === "restore" ? "restore" : "backups");
  const commands = $derived(restoreCommands(newest?.id));

  let refusal = $state<{ text: string; hint?: string } | undefined>();
  let asked = $state(false);
  const key = retryKey();
  const request = createMutation(() => ({
    mutationFn: async () => body(await api.POST("/api/v1/org/system/backups", { params: { header: key.headers({}) } })),
  }));

  async function backUp() {
    if (request.isPending) return;
    refusal = undefined;
    asked = false;
    try {
      await request.mutateAsync();
      key.done();
      asked = true;
    } catch (error) {
      if (error instanceof ApiError && error.errorClass === "backup_running") {
        refusal = { text: m.nowRunning() };
      } else if (error instanceof ApiError && error.status === 403) {
        refusal = { text: m.refused() };
      } else {
        const reason = error instanceof Error ? error.message : String(error);
        refusal = { text: m.nowFailed({ reason }), hint: error instanceof ApiError ? error.body?.hint : undefined };
      }
    }
    void client.invalidateQueries({ queryKey: backupsQuery().queryKey });
  }

  async function reread() {
    const fresh = await schedule.refetch();
    return fresh.isError ? undefined : fresh.data;
  }
</script>

<svelte:head>
  <title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>

{#snippet actions()}
  <!-- Not `disabled` while it asks: a disabled button would lose the focus. -->
  <button type="button" class="k-btn k-btn--primary" aria-disabled={request.isPending} onclick={backUp}>
    {request.isPending ? m.nowBusy() : m.now()}
  </button>
{/snippet}

{#snippet tabs()}
  {@const here = resolve("/(app)/org/system/backups")}
  <a class="k-tab" href={here} aria-current={tab === "backups" ? "page" : undefined}>{m.title()}</a>
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `here` is resolved -->
  <a class="k-tab" href="{here}?tab=restore" aria-current={tab === "restore" ? "page" : undefined}>{m.restoreTab()}</a>
{/snippet}

<div class="k-page">
  <PageHead
    title={m.title()}
    back={{ href: resolve("/(app)/org/system"), label: m.systemHealth() }}
    help={m.help()}
    actions={schedule.data && tab === "backups" ? actions : undefined}
    {tabs}
    tabsLabel={m.views()}
  />
  <!-- Hidden, not gone, while Restore is open: what was typed in the schedule stays. -->
  <div hidden={tab !== "backups"}>
    <div class="stack">
      {#if refusal}<BackupRefusal text={refusal.text} hint={refusal.hint} />{/if}
      <div role="status">
        {#if asked}<div class="k-callout k-callout--plain"><Icon name="check" />{m.nowDone()}</div>{/if}
      </div>
      {#if schedule.isPending}
        <Loading lines={6} />
      {:else if !schedule.data}
        <ErrorState read error={schedule.error} onRetry={() => schedule.refetch()} />
      {:else}
        <BackupScheduleForm schedule={schedule.data} {reread} />
        <section class="stack" aria-labelledby="{id}-l">
          <h2 id="{id}-l">{m.list()}</h2>
          {#if list.isPending}
            <Loading lines={4} />
          {:else if !list.data}
            <ErrorState read error={list.error} onRetry={() => list.refetch()} />
          {:else if backups.length === 0}
            <p>{m.empty()}</p>
            <p class="muted">{m.setUp()}</p>
            <BackupCommand command={SET_UP_COMMAND} label={m.copySetUp()} />
          {:else}
            <BackupList {backups} />
            <More {list} label={m.more()} />
          {/if}
        </section>
      {/if}
    </div>
  </div>

  {#if tab === "restore"}
    <section class="k-panel s-form" aria-labelledby="{id}-r">
      <div class="k-panel-head">
        <h2 id="{id}-r">{m.restore()}</h2>
        <HelpTip topic={m.restore()} help={m.restoreHelp()} />
      </div>
      <div class="k-panel-body stack">
        <div class="k-callout k-callout--warn">
          <Icon name="warn" />
          <div class="bk-warn">
            <p>{m.restoreLoses()}</p>
            <p>{m.restoreKit()}</p>
          </div>
        </div>
        {#if list.isPending}
          <Loading lines={4} />
        {:else if !list.data}
          <ErrorState read error={list.error} onRetry={() => list.refetch()} />
        {:else}
          <p>{m.restoreTry()}</p>
          <BackupCommand command={commands.attempt} label={m.copyTry()} />
          <p>{m.restoreRun()}</p>
          <BackupCommand command={commands.run} label={m.copyRun()} />
          <p class="muted">
            {newest ? m.restoreNewest({ time: whenText(newest.requested_at, locale(), timeZone()) }) : m.restoreNone()}
          </p>
        {/if}
      </div>
    </section>
  {/if}
</div>
