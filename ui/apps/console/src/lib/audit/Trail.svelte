<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An audit log (a workspace's, the organization's, or the installation's): the find box, the records newest first, a
     sentence each, and the open one at the right; on a phone the open one takes the page. It reads when a person opens
     it, searches, reads again or asks for more, and at no other time. -->
<script lang="ts">
  import "./audit.css";
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, keepPreviousData } from "@tanstack/svelte-query";
  import { tick, type Snippet } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import { saveCsv } from "#lib/csv.ts";
  import { dayText } from "#lib/day.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import * as m from "#lib/i18n/gen/audit.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { loadPart } from "#lib/nav.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Find from "./Find.svelte";
  import {
    addressOf,
    dayKey,
    filtersOf,
    NO_FILTERS,
    objectName,
    outcomeText,
    paramsOf,
    problemOf,
    searchOf,
    TIMES,
    type AuditFilters,
    type AuditTime,
  } from "./model.ts";
  import { actionsQuery, recordQuery, trailQuery, type ReadPage, type ReadRecord } from "./queries.ts";
  import { withWords, words } from "./words.svelte.ts";

  let {
    scope,
    read,
    readOne,
    path,
    keep = {},
    principal,
    people,
    teams = [],
    me,
    ws,
    personHref,
    accessHref,
    head,
  }: {
    /** The workspace, "/org" or "/install": what the cached pages belong to. */
    scope: string;
    read: ReadPage;
    /** Reads a record that is in the address and not in the rows. */
    readOne: ReadRecord;
    /** This page's resolved address, without its query: the query holds the search and the open record. */
    path: string;
    /** Parameters of the page's own that its address keeps, such as the open tab. */
    keep?: Record<string, string>;
    /** On one person's page: whose records these are, whatever the address says; the find box offers no person. */
    principal?: string;
    /** Absent: the records name no person, so the find box offers none. */
    people?: { id: string; name: string }[] | undefined;
    /** Named where a record is about one; the find box does not offer them. */
    teams?: { id: string; name: string }[];
    me?: { id: string; name: string } | undefined;
    /** The page of a person, if there is one the reader may open; without it names are plain text. */
    personHref?: ((id: string) => string | undefined) | undefined;
    /** The workspace whose tables the find box offers. */
    ws?: string | undefined;
    /** Where the reader may give a person access to an object by its name. */
    accessHref?: ((person: string, object: string) => string | undefined) | undefined;
    /** The page's title; on a phone an open record has a title of its own in its place. */
    head?: Snippet<[Snippet | undefined]>;
  } = $props();

  const known = $derived(new Map([...(people ?? []), ...teams, ...(me ? [me] : [])].map((p) => [p.id, p.name])));
  const phone = new MediaQuery("(max-width: 767px)");
  const params = $derived(shownUrl().searchParams);
  const filters = $derived.by(() => {
    const typed = filtersOf(params);
    return principal === undefined ? typed : { ...typed, principal };
  });
  /** What the address says of a search: a person the page gives is not part of it. */
  const asked = (f: AuditFilters) => searchOf(principal === undefined ? f : { ...f, principal: "" });
  /** The address's search without the open record: opening or closing a record must read nothing. */
  const own = $derived(asked(filters));
  let reads = $state(0);
  /** When the search ends, so its pages never shift. It moves in one step with the address, or with Read again: moved
      before the address, it would read the old search once more. */
  const asOf = $derived.by(() => {
    void own;
    void reads;
    return Date.now();
  });
  const problem = $derived(problemOf(filters, asOf));

  const trail = createInfiniteQuery(() => ({
    ...trailQuery(scope, (query, token) => withWords(read(query, token)), filters, asOf, reads),
    enabled: !problem,
    placeholderData: keepPreviousData,
  }));
  const actions = createQuery(() => actionsQuery());
  /** There once a read has answered. */
  const say = $derived(words());
  const rows = $derived(trail.data?.pages.flatMap((p) => p.items));
  const refused = $derived(trail.error instanceof ApiError ? trail.error.status : 0);

  const wanted = $derived(params.get("record") ?? "");
  const listed = $derived(rows?.find((e) => e.id === wanted));
  const settled = $derived(Boolean(problem) || (!trail.isPending && !trail.isPlaceholderData));
  const one = createQuery(() => ({
    ...recordQuery(scope, (id) => withWords(readOne(id)), wanted),
    enabled: wanted !== "" && settled && !listed,
  }));
  const opened = $derived(wanted ? (listed ?? one.data) : undefined);
  const readAgain = () => (reads += 1);
  const recordHref = (id: string) => addressOf(path, own, keep, id);

  function go(next: AuditFilters) {
    const to = asked(next);
    if (to === own) {
      if (wanted) closeRecord();
      readAgain();
      return;
    }
    // A search from a record takes the record's place, so Back returns to the list it was opened from.
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it
    void goto(addressOf(path, to, keep), { reset: false, replace: page.state.recordOpened ?? false });
  }

  function openRecord(event: MouseEvent, id: string) {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it
    void goto(recordHref(id), {
      shallow: true,
      reset: false,
      // Another record takes the open one's place: one Back returns to the list.
      ...(wanted
        ? { replace: true, state: { recordOpened: page.state.recordOpened ?? false } }
        : { state: { recordOpened: true } }),
    });
  }

  function closeRecord() {
    if (page.state.recordOpened) history.back();
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it
    else void goto(addressOf(path, own, keep), { replace: true, shallow: true, reset: false });
  }

  // The list keeps its place: closing a record returns to its row.
  const uid = $props.id();
  let last = "";
  $effect(() => {
    if (opened) last = opened.id;
    else if (last && !wanted) {
      const row = `${uid}-${last}`;
      last = "";
      void tick().then(() => {
        const at = document.activeElement;
        if (!at || at === document.body || at.closest(".au-record")) focusRow(row);
      });
    }
  });
  const focusRow = (row: string) => document.getElementById(row)?.querySelector("a")?.focus();
  $effect(() => {
    if (opened && phone.current) scrollTo(0, 0);
  });

  function onkeydown(e: KeyboardEvent) {
    const at = e.target instanceof Element && e.target.closest(".au-list, #k-right, .au-record");
    if (e.key !== "Escape" || e.defaultPrevented || !opened || !at) return;
    closeRecord();
  }
  /** The way back of a phone's record closes it, as the browser's own Back does. */
  function closes(el: HTMLElement) {
    const back = (e: MouseEvent) => {
      if (!(e.target instanceof Element && e.target.closest(".k-up"))) return;
      if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
      e.preventDefault();
      closeRecord();
    };
    el.addEventListener("click", back);
    return () => el.removeEventListener("click", back);
  }

  const clock = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), timeStyle: "short" }));
  const seconds = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), timeStyle: "medium" }));
  const DAY = 86_400_000;
  function dayWord(at: string): string {
    const day = dayKey(Date.parse(at));
    if (day === dayKey(asOf)) return m.timeToday();
    if (day === new Date(Date.parse(dayKey(asOf)) - DAY).toISOString().slice(0, 10)) return m.yesterday();
    return dayText(at, asOf, locale(), timeZone());
  }
  const days = $derived([...Map.groupBy(rows ?? [], (e) => dayKey(Date.parse(e.at)))]);

  showSection("right", () =>
    say && opened && !phone.current ? { label: say.heading(opened), body: beside, onclose: closeRecord } : undefined,
  );

  /** What the find box called the id it put in the address: the records may not name it. */
  let picked = $state.raw<{ id: string; name: string }>();
  function pick(change: Partial<AuditFilters>, name: string) {
    const id = change.principal ?? change.object_id;
    if (id) picked = { id, name: known.get(id) ?? name };
    go({ ...filters, ...change });
  }
  const chips = $derived.by((): { name: string; drop: Partial<AuditFilters> }[] => {
    const f = filters;
    const named = (id: string) => known.get(id) ?? (picked?.id === id ? picked.name : undefined);
    const of = f.object_id && rows?.find((e) => e.object?.id === f.object_id);
    const object = (of && objectName(of, known)) || named(f.object_id) || f.object_id;
    const byPerson = rows?.find((e) => e.principal?.id === f.principal)?.principal?.name;
    const agent = rows?.find((e) => e.actor?.id === f.actor)?.actor?.name;
    return [
      { name: principal === undefined ? (named(f.principal) ?? byPerson ?? f.principal) : "", drop: { principal: "" } },
      { name: agent ?? f.actor, drop: { actor: "" } },
      {
        name: f.action.endsWith(".") ? f.action : f.action && (say?.actionText(f.action) ?? f.action),
        drop: { action: "" },
      },
      { name: object || f.object_kind, drop: { object_kind: "", object_id: "" } },
      {
        name: f.outcome && ((f.outcome !== "allowed" && say?.heading(f)) || outcomeText(f.outcome)),
        drop: { outcome: "" },
      },
    ].filter((c) => c.name);
  });

  const TIME: Record<AuditTime, () => string> = {
    "1h": m.time1h,
    "24h": m.time24h,
    today: m.timeToday,
    "7d": m.time7d,
    "30d": m.time30d,
    dates: m.timeDates,
  };
  const times = $derived(TIMES.filter((t) => (t !== "1h" && t !== "24h") || t === filters.time));
  function setTime(time: AuditTime) {
    const last = { from: dayKey(asOf - 6 * DAY), to: dayKey(asOf) };
    go({ ...filters, from: "", to: "", time, ...(time === "dates" && last) });
  }
  let dates = $derived({ from: filters.from, to: filters.to });

  let collecting = $state(false);
  let partial = $state(0);
  let failed = $state.raw<unknown>();
  async function download() {
    [collecting, partial, failed] = [true, 0, undefined];
    const query = paramsOf(filters, asOf);
    try {
      const { allRecords, CSV_PAGE, csvName, csvOf } = await loadPart(() => import("./csv.ts"));
      const all = await allRecords((token) => read({ ...query, page_size: CSV_PAGE }, token));
      saveCsv(csvOf(all.items, known), csvName(scope, query.from, query.to, all.partial));
      if (all.partial) partial = all.items.length;
    } catch (e) {
      failed = e;
    }
    collecting = false;
  }

  const giveHref = $derived.by(() => {
    const e = opened;
    if (!e || e.outcome !== "denied" || !say?.isRead(e) || !e.principal || !e.object?.name) return undefined;
    return accessHref?.(e.principal.id, e.object.name);
  });
</script>

<svelte:window {onkeydown} />

{#snippet file()}
  {#if !phone.current}
    <button type="button" class="k-btn" disabled={collecting || !rows?.length} onclick={download}>
      {collecting ? m.downloading() : m.download()}
    </button>
  {/if}
{/snippet}

{#snippet period()}
  <select
    class="k-select"
    aria-label={m.time()}
    value={filters.time}
    onchange={(e) => setTime(e.currentTarget.value as AuditTime)}
  >
    {#each times as t (t)}<option value={t}>{TIME[t]()}</option>{/each}
  </select>
{/snippet}

{#snippet recordActions()}
  {#if say && opened}
    {@const e = opened}
    {@const name = say.nameOf(e, known)}
    {@const who = say.whoOf(e)}
    {#if giveHref}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it -->
      <a class="k-btn" href={giveHref}>{m.giveAccess()}</a>
    {:else if e.object?.id && name && say.namesObject(e) && filters.object_id !== e.object.id}
      <button
        type="button"
        class="k-btn"
        onclick={() => pick({ object_kind: e.object?.kind ?? "", object_id: e.object?.id ?? "" }, name)}
      >
        {m.allAbout({ name })}
      </button>
    {/if}
    {#if e.principal && principal === undefined && filters.principal !== e.principal.id}
      <button type="button" class="k-btn" onclick={() => pick({ principal: e.principal?.id ?? "" }, who)}>
        {m.allBy({ name: who })}
      </button>
    {/if}
  {/if}
{/snippet}

{#snippet record()}
  {#if say && opened}
    {#key opened.id}
      <say.Details
        entry={opened}
        names={known}
        when={m.dayAt({ day: dayWord(opened.at), time: seconds.format(Date.parse(opened.at)) })}
        person={opened.principal ? personHref?.(opened.principal.id) : undefined}
      />
    {/key}
  {/if}
{/snippet}

{#snippet beside()}
  {@render record()}
  <div class="au-buttons">{@render recordActions()}</div>
{/snippet}

{#snippet again()}
  <button type="button" class="k-btn k-btn--ghost" onclick={readAgain}>{m.refresh()}</button>
{/snippet}

{#snippet clear()}
  <button type="button" class="k-btn" onclick={() => go(NO_FILTERS)}>{m.clear()}</button>
{/snippet}

{#snippet none(title: string, body: string, filtered: boolean)}
  <Lazy load={() => import("#lib/states/Empty.svelte")}>
    {#snippet children(Empty)}<Empty {title} {body} heading={2} {...filtered && { actions: clear }} />{/snippet}
  </Lazy>
{/snippet}

{#if phone.current && say && opened}
  <div {@attach closes}>
    {#if head}
      <PageHead
        title={say.heading(opened)}
        back={{ href: addressOf(path, own, keep), label: m.title() }}
        actions={recordActions}
        bar
      />
      {@render record()}
    {:else}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it -->
      <a class="k-up" href={addressOf(path, own, keep)}>{m.title()}</a>
      <h2>{say.heading(opened)}</h2>
      {@render beside()}
    {/if}
  </div>
{:else}
  {@render head?.(file)}

  <div class="au-bar">
    <Find
      people={principal === undefined ? people : undefined}
      me={people && principal === undefined ? me : undefined}
      {ws}
      {say}
      actions={(actions.data ?? []).map((a) => a.action)}
      onpick={pick}
    />
    {@render period()}
  </div>
  {#if filters.time === "dates"}
    <form
      class="au-dates"
      onsubmit={(e) => {
        e.preventDefault();
        go({ ...filters, ...dates });
      }}
    >
      <label>{m.from()}<input class="k-input" type="date" bind:value={dates.from} /></label>
      <label>{m.to()}<input class="k-input" type="date" bind:value={dates.to} /></label>
      <button class="k-btn">{m.show()}</button>
    </form>
  {/if}
  {#if chips.length > 0}
    <div class="au-chips" role="group" aria-label={m.filters()}>
      {#each chips as chip (Object.keys(chip.drop)[0])}
        <button
          type="button"
          class="k-chip"
          aria-label={m.removeFilter({ name: chip.name })}
          onclick={() => go({ ...filters, ...chip.drop })}
        >
          {chip.name}<Icon name="x" small />
        </button>
      {/each}
    </div>
  {/if}

  {#if partial > 0}<p class="k-callout" role="status">{m.csvPartial({ count: partial })}</p>{/if}
  {#if failed}<ErrorState error={failed} onRetry={() => void download()} />{/if}
  {#if wanted && !listed && one.isError}
    {#if one.error instanceof ApiError && one.error.status === 404}
      <p class="k-callout" role="status">{m.recordMissing()}</p>
    {:else}
      <ErrorState read error={one.error} onRetry={() => void one.refetch()} />
    {/if}
  {/if}

  {#if problem}
    <p class="k-callout" role="status">{problem}</p>
  {:else if !rows && refused === 403 && filters.principal}
    {@render none(m.notYours(), m.notYoursBody(), true)}
  {:else if !rows && refused === 400}
    <ErrorState read error={trail.error} title={m.badSearch()} onRetry={readAgain} />
  {:else if !rows && trail.isError}
    <ErrorState read error={trail.error} onRetry={readAgain} />
  {:else if !rows || !say}
    <Loading />
  {:else}
    {#if rows.length === 0}
      {@render none(m.emptyTitle(), m.emptyBody(), own !== "")}
    {/if}
    <div class="au-list" aria-busy={trail.isPlaceholderData}>
      {#each days as [day, of] (day)}
        <section class="k-part">
          <h2>{dayWord(of[0]?.at ?? "")}</h2>
          <ul class="k-list k-list--facts">
            {#each of as e (e.id)}
              <ListRow
                id="{uid}-{e.id}"
                icon={say.iconOf(e, known)}
                {...e.outcome !== "allowed" && { tone: "warn" }}
                name={say.sentence(e, known)}
                href={recordHref(e.id)}
                onclick={(event) => openRecord(event, e.id)}
                open={e.id === opened?.id}
                line={say.lineOf(e, known, asOf)}
                end={clock.format(Date.parse(e.at))}
              />
            {/each}
          </ul>
        </section>
      {/each}
    </div>
    <div class="au-foot">
      {#if !trail.isPlaceholderData}<More list={trail} label={m.showMore()} />{/if}
      {#if !trail.isPlaceholderData}
        <span class="muted">{m.asOf({ time: clock.format(asOf) })}</span>
      {/if}
      {@render again()}
    </div>
  {/if}
{/if}
