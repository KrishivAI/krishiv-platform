<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Somebody asks for access: what for, what they would get, and the answer. What holds the data is opened with it where
     the person answering manages it, so that a yes is enough to reach it. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { nameOf } from "#lib/access/name.ts";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/decide.ts";
  import * as g from "#lib/i18n/gen/give.ts";
  import { momentText } from "#lib/moment.ts";
  import { approve, decline, requestsKey, type AccessRequest } from "#lib/requests/queries.ts";
  import { askedLevel, kindOf, requestLevels, verbsOf, type Level } from "#lib/share/levels.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import "./give.css";
  import Gets from "./Gets.svelte";
  import { canWord, openParents, reachQuery, type Target } from "./give.ts";

  let {
    ws,
    place,
    request,
    now,
    onanswer,
    onclose,
  }: {
    ws: string;
    /** The workspace by name, where there are several. */
    place?: string | undefined;
    request: AccessRequest;
    now: number;
    /** It was answered: what to say on the page. */
    onanswer: (said: string, partly: boolean) => void;
    onclose: () => void;
  } = $props();

  const client = useQueryClient();
  let open = $state(true);
  const name = $derived(nameOf(request.requester));
  const target = $derived<Target>({ id: request.object, kind: kindOf(request.object), name: request.name });
  const levels = $derived(requestLevels(request.object));
  const asked = $derived(levels.find((l) => l === askedLevel(request.object, request.verbs)));
  let chosen = $state<Level>();
  const level = $derived(chosen ?? asked);
  let sent = $state(false);
  // What was asked for is none of the levels on offer: whoever answers picks one, nothing is assumed.
  const mustPick = $derived(levels.length > 0 && level === undefined);
  const when = $derived(momentText(request.created_at, now));

  /** Set at once: `isPending` turns true a moment later, and a double click would answer twice. */
  let busy = false;
  const answer = createMutation(() => ({
    mutationFn: async (yes: boolean): Promise<{ said: string; partly: boolean }> => {
      const words = { name, object: request.name };
      if (!yes) {
        await decline(ws, request.id);
        return { said: m.declined(words), partly: false };
      }
      await approve(ws, request.id, level ? [...verbsOf(target.kind, level)] : request.verbs);
      let parents: readonly { name: string }[] = [];
      try {
        const reach = await client.fetchQuery({
          ...reachQuery(client, ws, target, request.requester.id),
          staleTime: 0,
        });
        parents = reach.open;
        await openParents(ws, request.requester.id, reach.open, null);
        return { said: m.given(words), partly: false };
      } catch (e) {
        // The answer itself stands.
        const reason = e instanceof ApiError ? e.message : String(e);
        const closed = parents.length > 0 ? parents.map((p) => p.name).join(", ") : request.name;
        return { said: m.givenClosed({ ...words, parents: closed, reason }), partly: true };
      }
    },
    onSuccess: async ({ said, partly }) => {
      // A read that began before the answer would bring the request back as open.
      await client.cancelQueries({ queryKey: requestsKey(ws) });
      onanswer(said, partly);
      open = false;
      void client.invalidateQueries({ queryKey: requestsKey(ws) });
      void client.invalidateQueries({ queryKey: ["w", ws, "grant"] });
    },
    onError: (error) => {
      if (error instanceof ApiError && error.status === 409)
        void client.invalidateQueries({ queryKey: requestsKey(ws) });
    },
    onSettled: () => {
      busy = false;
    },
  }));
  function send(yes: boolean) {
    if (busy) return;
    if (yes) {
      sent = true;
      if (mustPick) return;
    }
    busy = true;
    answer.mutate(yes);
  }
</script>

<FormDialog
  bind:open
  look="window"
  title={m.title({ name })}
  action={m.give()}
  busy={answer.isPending}
  locked={answer.isPending}
  onsubmit={() => send(true)}
  {onclose}
>
  {#snippet other()}
    <button type="button" class="k-btn" disabled={answer.isPending} onclick={() => send(false)}>{m.decline()}</button>
  {/snippet}
  <p class="muted">{request.message ? m.quoted({ message: request.message, when }) : m.asked({ when })}</p>
  {#if place}
    <Field label={m.where()}>
      {#snippet control(at)}<input class="k-input" readonly {...at} value={place} />{/snippet}
    </Field>
  {/if}
  <div class="g-fields g-fields--two">
    <Field label={g.data()}>
      {#snippet control(at)}<input class="k-input" readonly {...at} value={request.name} />{/snippet}
    </Field>
    {#if levels.length > 0}
      <Field label={g.can()} error={sent && mustPick ? m.pick() : undefined}>
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select
              class="k-select"
              {...at}
              value={level ?? ""}
              onchange={(e) => (chosen = e.currentTarget.value as Level)}
            >
              {#if !level}<option value="" disabled>{m.choose()}</option>{/if}
              {#each levels as l (l)}<option value={l}>{canWord(l)}</option>{/each}
            </select><Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
    {/if}
  </div>
  {#if level}<Gets {ws} {target} {level} grantee={request.requester.id} />{/if}
  {#snippet notice()}
    {#if answer.isError}
      <ErrorState
        error={answer.error}
        title={answer.error instanceof ApiError && answer.error.status === 409 ? m.answered() : undefined}
      />
    {/if}
  {/snippet}
</FormDialog>
