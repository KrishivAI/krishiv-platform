<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One compute of the list: what it has, what it used, who can use it and what runs on it now. What the server does
     not tell the person (the use, the names, the queries) is left out. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { queryName, queryWho } from "#lib/activity/rows.ts";
  import { api, body } from "#lib/api/client.ts";
  import { catalogKeys } from "#lib/catalog/keys.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { frameKeys } from "#lib/frame-query.ts";
  import RowDetails from "#lib/frame/RowDetails.svelte";
  import * as computes from "#lib/i18n/gen/computes.ts";
  import * as m from "#lib/i18n/gen/computes-list.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { longText } from "#lib/jobs/when.ts";
  import { DEFAULT_FILTERS, dedupe, summaryOf } from "#lib/queries/model.ts";
  import { liveQuery } from "#lib/queries/queries.ts";
  import { ranInSearch } from "#lib/queries/record.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { usageKeys } from "#lib/usage/keys.ts";
  import { rangeOf } from "#lib/usage/model.ts";
  import ChangeCompute from "./ChangeCompute.svelte";
  import Confirm from "./Confirm.svelte";
  import { healthText, price, rights, rowAction, type Compute } from "./model.ts";
  import { computeLine, failedAtStart, idleText, sizeText, users, whyText } from "./rows.ts";
  import { computeSizesQuery } from "./sizes.ts";

  let {
    ws,
    name,
    compute: c,
    phone,
    list,
    close,
  }: {
    ws: string;
    name: string;
    /** Nothing: the list has no compute of this name. */
    compute: Compute | undefined;
    phone: boolean;
    list: string;
    close: () => void;
  } = $props();

  const client = useQueryClient();
  const id = $derived(c?.id ?? "");
  const running = $derived(c?.state === "running");

  let now = $state(Date.now());
  $effect(() => {
    if (!running) return;
    now = Date.now();
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });

  const sizes = createQuery(() => computeSizesQuery(ws));
  const caps = createQuery(() => capabilitiesQuery(ws));
  const me = createQuery(() => meQuery());
  const object = $derived(`compute/${id}`);
  const grants = createQuery(() => ({
    queryKey: catalogKeys.grants(ws, object),
    queryFn: async () => body(await api.GET("/api/v1/w/{ws}/grants", { params: { path: { ws }, query: { object } } })),
    enabled: id !== "",
    retry: false,
  }));
  const usage = createQuery(() => ({
    queryKey: usageKeys.usage(ws, { period: "month", by: "compute" }),
    queryFn: async () =>
      body(
        await api.GET("/api/v1/w/{ws}/usage", {
          params: { path: { ws }, query: { group_by: "compute", ...rangeOf("month", Date.now()) } },
        }),
      ),
    retry: false,
  }));

  const everyone = $derived((caps.data?.monitor?.length ?? 0) > 0);
  const queries = createQuery(() =>
    liveQuery(
      ws,
      { ...DEFAULT_FILTERS, person: everyone ? "everyone" : "me", compute: name },
      { me: me.data?.id, compute: id },
      running && me.isSuccess && (caps.isSuccess || isNotServed(caps.error)),
    ),
  );
  const live = $derived(
    running
      ? dedupe((queries.data ?? []).map((r) => summaryOf(r, me.data?.id, () => name))).filter(
          (q) => q.state === "running",
        )
      : [],
  );

  const facts = $derived.by(() => {
    if (!c) return [];
    const cost = price(sizes.data?.items.find((s) => s.name === c.size));
    const hours = usage.data?.groups.find((g) => g.compute === c.id)?.core_hours;
    const month = new Intl.DateTimeFormat(locale(), { month: "long", timeZone: "UTC" }).format(now);
    const who = grants.data && users(grants.data);
    const out: [string, string | undefined][] = [
      [m.state(), c.state === "failed" ? undefined : computeLine(c, now, locale())],
      [m.size(), sizeText(c.size, sizes.data?.items, locale())],
      [m.stopsWhenIdle(), idleText(c.idle_timeout)],
      [m.costsHour(), cost ?? undefined],
      [
        m.usedIn({ month }),
        hours == null
          ? undefined
          : m.coreHours({ n: new Intl.NumberFormat(locale(), { maximumFractionDigits: 1 }).format(hours) }),
      ],
      [m.canUse(), who?.length ? new Intl.ListFormat(locale()).format(who) : undefined],
    ];
    return out.filter((f): f is [string, string] => !!f[1]);
  });

  // Start acts at once: it costs only while it runs. Stop asks first.
  let asking = $state(false);
  let changing = $state(false);
  let engine = $state(false);
  const engineWindow = () => import("./EngineWindow.svelte");
  const act = $derived(c ? rowAction(c) : null);
  const manage = $derived(c !== undefined && rights(c).manage && c.backend !== "registered");
  const lifecycle = createMutation(() => ({
    mutationFn: async (verb: "start" | "stop") => {
      const params = { params: { path: { ws, compute: name } } };
      if (verb === "start") await api.POST("/api/v1/w/{ws}/computes/{compute}:start", params);
      else await api.POST("/api/v1/w/{ws}/computes/{compute}:stop", params);
    },
    onSettled: () => {
      asking = false;
      return client.invalidateQueries({ queryKey: frameKeys.computeAll(ws) });
    },
  }));
</script>

{#snippet actions()}
  {#if act}
    <button
      class="k-btn"
      type="button"
      disabled={lifecycle.isPending}
      onclick={() => (act === "start" ? lifecycle.mutate("start") : (asking = true))}
    >
      {act === "start" ? computes.start() : computes.stop()}
    </button>
  {/if}
  {#if manage}
    <button class="k-btn" type="button" onclick={() => (changing = true)}>
      {c?.state === "failed" ? m.changeSize() : m.change()}
    </button>
  {/if}
{/snippet}

<RowDetails label={name} back={computes.title()} {phone} {list} {close} actions={act || manage ? actions : undefined}>
  {#if c}
    {#if c.state === "failed"}
      <div class="k-error" role="note">
        <Icon name="err" />
        <h3>{failedAtStart(c) ? m.startFailed({ name }) : m.failed({ name })}</h3>
        <p>{whyText(c.last_failure?.reason)}</p>
        {#if c.last_failure}
          <details>
            <summary>{m.support()}</summary>
            <p><code>{c.last_failure.reason}</code> {c.last_failure.message}</p>
          </details>
        {/if}
      </div>
    {/if}
    {#if c.state === "starting" && c.start_waiting}
      <details>
        <summary>{m.support()}</summary>
        <p><code>{c.start_waiting.reason}</code> {c.start_waiting.message}</p>
      </details>
    {/if}
    {#if lifecycle.isError}
      <ErrorState
        error={lifecycle.error}
        title={lifecycle.variables === "stop" ? m.stopFailed({ name }) : m.startRefused({ name })}
        detail={lifecycle.error instanceof Error ? lifecycle.error.message : undefined}
      />
    {/if}
    {#if c.health_reason}<p>{healthText(c.health_reason)}</p>{/if}
    <dl class="rd-set">
      {#each facts as [label, value] (label)}<div>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>{/each}
    </dl>
    {#if live.length > 0}
      <h3>{m.runningNow()}</h3>
      <ul class="k-list">
        {#each live as q (q.key)}
          {@const began = Date.parse(q.started_at ?? q.submitted_at ?? "")}
          <!-- The engine's id alone may be another query's, on another compute or in another session. -->
          <ListRow
            icon="code"
            name={queryName(q)}
            href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q.id }) +
              ranInSearch({ compute: q.compute_id, session: q.session })}
            line={queryWho(q)}
            end={Number.isFinite(began) ? longText(Math.max(0, now - began), locale()) : undefined}
          />
        {/each}
      </ul>
    {/if}
    <p><a href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: name })}>{m.connectProgram()}</a></p>
  {:else}
    <Empty title={m.gone()} body={m.goneBody()} />
  {/if}
</RowDetails>

{#if c}
  <Confirm
    bind:open={asking}
    title={computes.stopTitle({ name })}
    action={computes.stop()}
    busy={lifecycle.isPending}
    onconfirm={() => lifecycle.mutate("stop")}
  >
    {#if c.running_queries}<p>{computes.stopRunning({ count: c.running_queries })}</p>{/if}
    <p>{computes.stopBody()}</p>
  </Confirm>
  {#if changing}
    <ChangeCompute
      {ws}
      compute={c}
      onclose={() => (changing = false)}
      onengine={() => ((changing = false), (engine = true))}
    />
  {/if}
  {#if engine}
    <Lazy load={engineWindow}>
      {#snippet children(EngineWindow)}<EngineWindow {ws} compute={c} onclose={() => (engine = false)} />{/snippet}
    </Lazy>
  {/if}
{/if}
