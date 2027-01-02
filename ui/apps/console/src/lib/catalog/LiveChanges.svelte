<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A PostgreSQL connection's "Live changes" tab: the replication slots of its server with what is wrong with them, and,
     for people who manage it, what prepares the server. A slot made elsewhere is only watched, never dropped; one that
     Krishiv made and lost control of is dropped or marked as handled here. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/livechanges.ts";
  import * as w from "#lib/i18n/gen/livewizard.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { joined } from "#lib/settings/joined.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import type { Connection } from "./external.ts";
  import { catalogKeys as keys } from "./keys.ts";
  import OrphanedSlot from "./OrphanedSlot.svelte";
  import { LIVE_CHANGES_SERVED } from "./served.ts";
  import { CHECK_EVERY_MS, orphaned, slotNameOk, slotRow, slotsQuery, type Slot } from "./slots.ts";
  import SourceSetup from "./SourceSetup.svelte";

  let { ws, connection, manages }: { ws: string; connection: Connection; manages: boolean } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), enabled: LIVE_CHANGES_SERVED && manages }));
  const copies = $derived(LIVE_CHANGES_SERVED && manages && (caps.data?.create.includes("pipeline") ?? false));
  const wizard = $derived(
    `${resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__live" })}?connection=${encodeURIComponent(connection.id)}`,
  );
  const slots = createQuery(() => ({ ...slotsQuery(ws, connection.id), refetchInterval: CHECK_EVERY_MS }));
  const again = () => client.invalidateQueries({ queryKey: keys.slots(ws) });
  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  // Goes on when a read fails: a slot that is not checked any more turns into one that is not seen.
  let clock = $state(Date.now());
  const now = $derived(Math.max(clock, slots.dataUpdatedAt));
  $effect(() => {
    const timer = setInterval(() => (clock = Date.now()), CHECK_EVERY_MS);
    return () => clearInterval(timer);
  });

  let watching = $state(false);
  let name = $state("");
  let asked = $state(false);
  const wrong = $derived(asked && !slotNameOk(name.trim()) ? m.slotNameBad() : undefined);
  const watch = createMutation(() => ({
    mutationFn: async (slot_name: string) =>
      body(
        await api.POST("/api/v1/w/{ws}/connections/{con}/slots", {
          params: { path: { ws, con: connection.id } },
          body: { slot_name },
        }),
      ),
    onSuccess: () => {
      watching = false;
      return again();
    },
  }));
  const twice = $derived(watch.error instanceof ApiError && watch.error.status === 409);

  let stopping = $state(false);
  let which = $state.raw<Slot>();
  const stop = createMutation(() => ({
    mutationFn: async (slot: Slot) => {
      try {
        await api.DELETE("/api/v1/w/{ws}/connections/{con}/slots/{slot}", {
          params: { path: { ws, con: connection.id, slot: slot.id } },
        });
      } catch (e) {
        // Someone else stopped it first.
        if (!(e instanceof ApiError && e.status === 404)) throw e;
      }
    },
    onSuccess: () => {
      stopping = false;
      return again();
    },
  }));

  let ending = $state(false);
  let orphan = $state.raw<{ slot: Slot; how: "drop" | "handled" }>();
  const endIt = (slot: Slot, how: "drop" | "handled") => {
    orphan = { slot, how };
    ending = true;
  };
  /** A watched slot can be let go; the other rows lead somewhere only with the routes for live changes. */
  const acts = (slot: Slot) =>
    slot.origin === "watched" || (LIVE_CHANGES_SERVED && (orphaned(slot) || Boolean(slot.pipeline_id)));
</script>

{#if copies}
  <section class="k-part" aria-labelledby="{id}-copy">
    <div class="k-part-head">
      <h2 id="{id}-copy">{w.start()}</h2>
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, plus its query string -->
      <a class="k-btn" href={wizard}>{w.startDo()}</a>
    </div>
    <p>{w.startBody()}</p>
  </section>
{/if}
<section aria-labelledby="{id}-slots">
  <div class="k-part-head">
    <div class="head">
      <h2 id="{id}-slots">{m.slots()}</h2>
      <HelpTip topic={m.slots()} help={m.slotsHelp()} />
    </div>
    {#if manages}
      <button
        class="k-btn k-btn--ghost"
        type="button"
        onclick={() => {
          name = "";
          asked = false;
          watch.reset();
          watching = true;
        }}
      >
        {m.watch()}
      </button>
    {/if}
  </div>
  {#if slots.isPending}
    <Loading lines={2} />
  {:else if slots.isLoadingError}
    <ErrorState read error={slots.error} onRetry={() => slots.refetch()} />
  {:else}
    {#if slots.isRefetchError}
      <p class="k-callout k-callout--warn" role="status">{m.listLost({ when: when.format(slots.dataUpdatedAt) })}</p>
    {/if}
    {#if slots.data?.length}
      <ul class="k-list k-list--facts" aria-labelledby="{id}-slots">
        {#each slots.data as slot (slot.id)}
          {@const row = slotRow(slot, now, locale(), (at) => when.format(Date.parse(at)))}
          {#snippet menu()}
            <MoreMenu name={slot.slot_name}>
              {#snippet items(close)}
                {#if slot.origin === "watched"}
                  <button
                    role="menuitem"
                    onclick={() => {
                      close();
                      which = slot;
                      stop.reset();
                      stopping = true;
                    }}
                  >
                    {m.stop()}
                  </button>
                {:else}
                  {#if slot.pipeline_id}
                    <a
                      role="menuitem"
                      href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: slot.pipeline_id })}
                    >
                      {m.openPipeline()}
                    </a>
                  {/if}
                  {#if orphaned(slot)}
                    <button
                      role="menuitem"
                      onclick={() => {
                        close();
                        endIt(slot, "handled");
                      }}
                    >
                      {m.handled()}
                    </button>
                    {#if slot.orphan_cause !== "not_ours"}
                      <button
                        role="menuitem"
                        class="danger"
                        onclick={() => {
                          close();
                          endIt(slot, "drop");
                        }}
                      >
                        {m.drop()}
                      </button>
                    {/if}
                  {/if}
                {/if}
              {/snippet}
            </MoreMenu>
          {/snippet}
          <ListRow
            icon={row.tone ?? "db"}
            tone={row.tone}
            name={slot.slot_name}
            line={joined(row.says)}
            end={manages && acts(slot) ? menu : undefined}
          />
        {/each}
      </ul>
    {:else}
      <p class="muted">{m.none()}</p>
    {/if}
  {/if}
</section>
{#if manages}<SourceSetup {ws} {connection} />{/if}

<FormDialog
  bind:open={watching}
  title={m.watchTitle()}
  action={m.watchDo()}
  busy={watch.isPending}
  onsubmit={() => {
    asked = true;
    if (slotNameOk(name.trim())) watch.mutate(name.trim());
  }}
>
  <Field
    label={m.slotName()}
    help={m.watchHelp()}
    error={wrong ?? (twice && name.trim() === watch.variables ? m.watchTwice() : undefined)}
  >
    {#snippet control(at)}
      <input class="k-input" autocomplete="off" autocapitalize="none" spellcheck="false" {...at} bind:value={name} />
    {/snippet}
  </Field>
  {#snippet notice()}
    {#if watch.isError && !twice}<ErrorState error={watch.error} title={m.watchFailed()} />{/if}
  {/snippet}
</FormDialog>

{#if which}
  {@const slot = which}
  <Confirm
    bind:open={stopping}
    title={m.stopTitle({ name: slot.slot_name })}
    action={m.stop()}
    busy={stop.isPending}
    onconfirm={() => stop.mutate(slot)}
  >
    <p>{m.stopBody()}</p>
    {#if stop.isError}<ErrorState error={stop.error} title={m.stopFailed()} />{/if}
  </Confirm>
{/if}
{#if orphan}
  {#key orphan}<OrphanedSlot {ws} {...orphan} bind:open={ending} onchanged={again} />{/key}
{/if}

<style>
  .head {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }
  h2 {
    font: var(--t-section);
  }
</style>
