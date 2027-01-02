<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Copies a table again, in two steps: a reason, for which the server says what it costs, and then the confirmation by
     the target table's name, as that table is emptied. It is put on the page to open it. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { serverProblems } from "#lib/catalog/connection-values.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/pipelines-streams.ts";
  import * as slotText from "#lib/i18n/gen/pipelines-slots.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import ReasonField from "./ReasonField.svelte";
  import { publicationText, slotKey } from "./slots.ts";
  import { askResync, confirmResync, reasonProblem, roughTime, type Resync, type Stream } from "./streams.ts";

  let {
    ws,
    stream,
    onchanged,
    onclosed,
  }: { ws: string; stream: Stream; onchanged: () => unknown; onclosed: () => void } = $props();

  let asking = $state(true);
  let confirming = $state(false);
  let reason = $state("");
  let sent = $state(false);
  let request = $state.raw<Resync>();

  $effect(() => {
    if (!asking && !confirming) onclosed();
  });

  const askKey = retryKey();
  const ask = createMutation(() => ({
    mutationFn: () => {
      const why = reason.trim();
      return askResync(ws, stream.id, why, askKey.headers(why));
    },
    onSuccess: (made) => {
      askKey.done();
      // It was closed meanwhile: nothing was changed, and the estimate runs out by itself.
      if (!asking) return;
      request = made;
      confirming = true;
      asking = false;
    },
  }));
  const problem = $derived(
    (sent ? reasonProblem(reason) : undefined) ?? serverProblems(ask.error, { reason: "" })["reason"],
  );

  const confirmKey = retryKey();
  const confirm = createMutation(() => ({
    mutationFn: (id: string) => confirmResync(ws, id, stream.target_table, confirmKey.headers(id)),
    onSuccess: () => {
      confirmKey.done();
      confirming = false;
    },
    onSettled: () => onchanged(),
  }));

  const cost = $derived.by(() => {
    const { rows, seconds } = request?.estimate ?? {};
    const many = typeof rows === "number" ? new Intl.NumberFormat(locale()).format(rows) : undefined;
    const time = typeof seconds === "number" ? roughTime(seconds, locale()) : undefined;
    if (many !== undefined && time !== undefined) return m.resyncCost({ rows: many, time });
    if (many !== undefined) return m.resyncRows({ rows: many });
    return time === undefined ? m.resyncUnknown() : m.resyncTime({ time });
  });
</script>

<FormDialog
  bind:open={asking}
  title={m.resyncTitle({ table: stream.source_object })}
  action={m.resyncAsk()}
  busy={ask.isPending}
  onsubmit={() => {
    sent = true;
    if (reasonProblem(reason) === undefined) ask.mutate();
  }}
>
  <p>{m.resyncBody()}</p>
  <ReasonField bind:reason error={problem} />
  {#if ask.isError && problem === undefined}<ErrorState error={ask.error} title={m.askFailed()} />{/if}
</FormDialog>

<Confirm
  bind:open={confirming}
  title={m.resyncConfirmTitle({ table: stream.target_table })}
  action={m.resyncConfirm()}
  danger
  busy={confirm.isPending}
  typed={stream.target_table}
  typedLabel={m.typeName({ name: stream.target_table })}
  onconfirm={() => {
    if (request) confirm.mutate(request.id);
  }}
>
  {#each request?.warnings ?? [] as warning (warning)}<p>{warning}</p>{/each}
  {#each request?.slots ?? [] as s (slotKey(s))}
    <p>
      <strong>{(s.action === "drop" ? slotText.drop : slotText.create)({ slot: s.slot_name })}</strong><br />
      {slotText.inDatabase({ database: s.database, server: s.server })}
      {publicationText(s) ?? ""}
    </p>
  {/each}
  <p>{cost}</p>
  {#if confirm.isError}<ErrorState error={confirm.error} title={m.resyncFailed()} />{/if}
</Confirm>
