<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- System, `/org/system`: whether this install works. What is wrong comes first, with what to do; then a row for each
     part, the backups, and the version. The health is read every 30 s while the page is visible. When the server says
     it cannot reach its database the page shows no part at all, only that and the command to run on the machine: old
     figures would look like an answer. After any other failure it keeps them and says they may be old. -->
<script lang="ts">
  import "#lib/health/system.css";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { onMount } from "svelte";
  import { resolve } from "$app/paths";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { dayText } from "#lib/day.ts";
  import { diskSize } from "#lib/format.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { backTo } from "#lib/frame/back-to.ts";
  import { organizationQuery } from "#lib/frame/organization.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import Problem from "#lib/health/Problem.svelte";
  import { POLL_MS, systemHealthQuery } from "#lib/health/queries.ts";
  import { stateView } from "#lib/health/state.ts";
  import {
    figures,
    healthRows,
    STATUS_COMMAND,
    systemPart,
    systemReason,
    whatToDo,
    wrongParts,
  } from "#lib/health/system.ts";
  import * as b from "#lib/i18n/gen/backups.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as h from "#lib/i18n/gen/health-states.ts";
  import * as m from "#lib/i18n/gen/system.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { madeText, scheduleText } from "#lib/org/backup-words.ts";
  import { backupsQuery, failureText, scheduleQuery, standingOf, stateText } from "#lib/org/backups.ts";
  import { workspacesQuery } from "#lib/session.ts";
  import { computesLine } from "#lib/settings/computes-line.ts";
  import { joined } from "#lib/settings/joined.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const client = useQueryClient();
  const health = createQuery(() => systemHealthQuery());
  const schedule = createQuery(() => scheduleQuery());
  const list = createInfiniteQuery(() => backupsQuery());
  const organization = createQuery(organizationQuery);
  const spaces = createQuery(workspacesQuery);
  const ws = $derived(backTo(spaces.data));
  // As often as the parts: the page says of both together that they work.
  const computes = createQuery(() => ({
    ...computesQuery(ws ?? ""),
    enabled: ws !== undefined,
    staleTime: 0,
    refetchInterval: POLL_MS,
  }));
  $effect(() => getLive()?.watch(["backup_schedule.update", "backup.create", "backup.finish", "backup.expire"]));

  let now = $state(Date.now());
  onMount(() => {
    const tick = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(tick);
  });
  const reader = $derived({ now, locale: locale(), timeZone: timeZone() });
  const day = (iso: string) => dayText(iso, now, locale(), timeZone());

  const unreachable = $derived(health.error instanceof ApiError && health.error.code === "unavailable");
  const data = $derived(unreachable ? undefined : health.data);
  const rows = $derived(data ? healthRows(data, day, locale()) : []);

  const backups = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const standing = $derived(standingOf(backups));
  const last = $derived(standing.last);
  const failed = $derived(standing.failed);
  // What the list says of the last backups in full is not said again by the part's one word.
  const wrong = $derived(
    wrongParts(data?.parts ?? []).filter(
      (p) => p.part !== "backup" || !failed || (p.reason !== "failures" && p.reason !== "overdue"),
    ),
  );
  // An answer that a later read could not confirm says nothing about now.
  const running = $derived(
    computes.isError || !computes.data ? undefined : computesLine(computes.data.items, new Intl.NumberFormat(locale())),
  );
  // Computes that are not read, or could not be, are not said to work.
  const computesWork = $derived(spaces.isSuccess && (ws === undefined || (computes.isSuccess && !running?.tone)));
  const works = $derived(
    data &&
      data.parts.length > 0 &&
      !health.error &&
      !failed &&
      !wrong.length &&
      !rows.some((r) => r.tone) &&
      computesWork,
  );
  const checked = $derived(
    data &&
      new Intl.DateTimeFormat(locale(), { timeStyle: "short", timeZone: timeZone() }).format(
        Date.parse(data.checked_at),
      ),
  );

  // Loaded once the page is up, not when it is needed: what it says may be that the network is gone.
  const refusalBox = () => import("#lib/org/BackupRefusal.svelte");
  onMount(() => void refusalBox().catch(() => undefined));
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
        refusal = { text: b.nowRunning() };
      } else if (error instanceof ApiError && error.status === 403) {
        refusal = { text: b.refused() };
      } else {
        const reason = error instanceof Error ? error.message : String(error);
        const hint = error instanceof ApiError ? error.body?.hint : undefined;
        refusal = { text: b.nowFailed({ reason }), ...(hint && { hint }) };
      }
    }
    void client.invalidateQueries({ queryKey: backupsQuery().queryKey });
  }

  let changing = $state(false);
  const scheduleWindow = () => import("#lib/org/BackupScheduleWindow.svelte");
  const setUp = () => import("#lib/org/BackupSetUp.svelte");
  async function reread() {
    const fresh = await schedule.refetch();
    return fresh.isError ? undefined : fresh.data;
  }
  const seenNow = (el: HTMLElement) => el.scrollIntoView({ block: "center" });
</script>

<svelte:head>
  <title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>

{#snippet actions()}
  <!-- Not `disabled` while it asks: a disabled button would lose the focus. -->
  <button type="button" class="k-btn" aria-disabled={request.isPending} onclick={backUp}>
    {request.isPending ? b.nowBusy() : b.now()}
  </button>
{/snippet}

{#snippet change()}
  <button type="button" class="k-btn k-btn--ghost" aria-label={m.changeSchedule()} onclick={() => (changing = true)}>
    {m.change()}
  </button>
{/snippet}

<div class="k-page">
  <PageHead
    title={m.title()}
    lead={!works || !checked
      ? undefined
      : severalWorkspaces() && ws !== undefined
        ? m.allWorksIn({ name: ws, time: checked })
        : m.allWorks({ time: checked })}
    help={m.help()}
    actions={schedule.data && !unreachable ? actions : undefined}
    bar={failed !== undefined}
  />

  {#if refusal}
    {@const { text, hint } = refusal}
    <Lazy load={refusalBox}>{#snippet children(Refusal)}<Refusal {text} {hint} />{/snippet}</Lazy>
  {/if}
  {#if asked}
    <div class="k-callout k-callout--plain" role="status" {@attach seenNow}><Icon name="check" />{b.nowDone()}</div>
  {/if}

  {#if unreachable}
    <ErrorState read title={m.unreachableTitle()} error={health.error} onRetry={() => void health.refetch()} />
    <div class="stack sy-unreachable">
      <p>{m.unreachableBody()}</p>
      <p><code>{STATUS_COMMAND}</code></p>
    </div>
  {:else if !data && health.error}
    <ErrorState read error={health.error} onRetry={() => void health.refetch()} />
  {:else if !data}
    <Loading stage={m.stage()} lines={4} />
  {:else}
    {#if health.error}
      <ErrorState read title={h.stale()} error={health.error} onRetry={() => void health.refetch()} />
    {/if}
    {#if failed}
      <Problem
        title={last
          ? m.noBackupSince({ day: day(last.requested_at) })
          : list.hasNextPage
            ? m.lastFailed()
            : m.noBackupYet()}
        support={[
          [m.backup(), failed.id],
          [m.asked(), failed.requested_at],
          [m.reason(), failed.reason ?? failed.state],
        ]}
      >
        {[failureText(failed), failed.reason === "disk_full" ? m.makeRoom() : "", m.dataSafe()]
          .filter(Boolean)
          .join(" ")}
      </Problem>
    {/if}
    {#each wrong as part (part.part)}
      <Problem
        title={systemReason(part) ?? `${systemPart(part.part)}: ${stateView(part.state).word}`}
        tone={part.state === "failing" ? "err" : "warn"}
        support={[
          [m.part(), part.part],
          [m.state(), part.reason ? `${part.state}, ${part.reason}` : part.state],
          ...figures(part, locale()).map((f) => [f.name, f.value] as const),
          [m.checked(), data.checked_at],
          // The server's own text, in English.
          ...(part.fix ? [[m.serverSays(), part.fix.replaceAll("`", "")] as const] : []),
        ]}
      >
        {whatToDo(part)}
      </Problem>
    {/each}

    <section class="k-part" aria-label={m.health()}>
      <h2>{m.health()}</h2>
      <ul class="k-list k-list--facts">
        {#if ws !== undefined}
          <ListRow
            icon={running?.tone ?? "cpu"}
            tone={running?.tone}
            name={severalWorkspaces() ? m.computesIn({ name: ws }) : m.computes()}
            href={resolve("/(app)/w/[ws]/computes", { ws })}
            line={running?.text ?? (computes.isError ? h.stateUnavailable() : undefined)}
          />
        {/if}
        {#each rows as row (row.id)}
          <ListRow icon={row.icon} tone={row.tone} name={row.name} line={row.line} end={row.end} />
        {/each}
      </ul>
      {#if data.parts.length === 0}<p class="muted">{m.noParts()}</p>{/if}
    </section>

    {#if !isNotServed(schedule.error) || !isNotServed(list.error)}
      <section class="k-part" aria-label={m.backupsTitle()}>
        <h2>{m.backupsTitle()}</h2>
        {#if schedule.isPending || list.isPending}
          <Loading lines={3} />
        {:else if !schedule.data || !list.data}
          <ErrorState
            read
            error={schedule.error ?? list.error}
            onRetry={() => void Promise.all([schedule.refetch(), list.refetch()])}
          />
        {:else}
          <ul class="k-list k-list--facts">
            <ListRow
              icon={failed ? "err" : last ? "check" : "hist"}
              tone={failed ? "err" : undefined}
              name={m.lastBackup()}
              href={resolve("/(app)/org/system/backups")}
              line={last
                ? joined([
                    madeText(last.requested_at, reader),
                    last.size_bytes == null ? "" : diskSize(last.size_bytes, locale()),
                  ])
                : list.hasNextPage
                  ? m.noneNewest({ count: backups.length })
                  : m.noneYet()}
              end={standing.open
                ? stateText(standing.open.state)
                : failed && (last || !list.hasNextPage)
                  ? (last ? m.failedSince : m.failedAll)({ count: standing.failures })
                  : undefined}
            />
            {#if last}
              <ListRow
                icon="refresh"
                name={m.lastTest()}
                href={`${resolve("/(app)/org/system/backups")}?tab=restore`}
                line={standing.tried
                  ? day(standing.tried)
                  : list.hasNextPage
                    ? m.notTriedNewest({ count: backups.length })
                    : m.notTried()}
                end={standing.tried ? m.passed() : undefined}
              />
            {/if}
            <ListRow
              icon="jobs"
              name={m.schedule()}
              line={joined([scheduleText(schedule.data, reader), m.kept({ count: schedule.data.keep })])}
              end={change}
            />
          </ul>
          {#if backups.length === 0}<div class="sy-setup">
              <Lazy load={setUp}>{#snippet children(SetUp)}<SetUp />{/snippet}</Lazy>
            </div>{/if}
        {/if}
      </section>
    {/if}

    <section class="k-part" aria-label={m.versionTitle()}>
      <h2>{m.versionTitle()}</h2>
      <ul class="k-list k-list--facts">
        <ListRow
          icon="info"
          name={m.release({ release: data.version.release })}
          line={organization.data ? m.installed({ day: day(organization.data.created_at) }) : undefined}
        />
      </ul>
      <details class="sy-support">
        <summary>{m.forSupport()}</summary>
        <dl>
          {#each [[m.versionPlatform(), data.version.platform], [m.versionSchema(), data.version.schema_release ?? m.versionNotRead()], [m.versionOldest(), data.version.oldest_release ?? m.versionNotRead()]] as [name, value] (name)}<div>
              <dt>{name}</dt>
              <dd>{value}</dd>
            </div>{/each}
        </dl>
      </details>
    </section>
  {/if}
</div>

{#if changing && schedule.data}
  {@const read = schedule.data}
  <Lazy load={scheduleWindow}>
    {#snippet children(ScheduleWindow)}
      <ScheduleWindow schedule={read} {reread} onclose={() => (changing = false)} />
    {/snippet}
  </Lazy>
{/if}
