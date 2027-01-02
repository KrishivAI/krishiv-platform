<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The question before a pipeline that reads a database's changes is paused: the database keeps its log meanwhile. -->
<script lang="ts">
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as flow from "#lib/i18n/gen/pipelines-flow.ts";
  import * as m from "#lib/i18n/gen/pipelines-slots.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import { slotsAtStake, type SlotAtStake } from "./slots.ts";
  import SlotStake from "./SlotStake.svelte";

  let {
    name,
    slots,
    busy,
    error,
    open = $bindable(),
    onconfirm,
  }: {
    /** The pipeline's. */
    name: string;
    /** At least one; they share one name. */
    slots: SlotAtStake[];
    busy: boolean;
    /** Why the last try was refused. */
    error: unknown;
    open: boolean;
    onconfirm: (slot: string) => void;
  } = $props();

  const slot = $derived(slots[0]?.name ?? "");
</script>

<Confirm
  bind:open
  title={m.pauseTitle({ name })}
  action={m.pause()}
  danger
  {busy}
  typed={slot}
  typedLabel={m.typeName({ name: slot })}
  onconfirm={() => onconfirm(slot)}
>
  <p>{m.pauseBody({ slot })}</p>
  <SlotStake {slots} />
  {#if error && slotsAtStake(error).length === 0}<ErrorState {error} title={flow.pauseFailed()} />{/if}
</Confirm>
