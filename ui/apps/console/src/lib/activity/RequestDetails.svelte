<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One request for access, with the answer to it. The server has no read of one request: it is looked for in the list,
     which is read on until the request is found. -->
<script lang="ts">
  import {
    createInfiniteQuery,
    createMutation,
    createQuery,
    useQueryClient,
    type InfiniteData,
  } from "@tanstack/svelte-query";
  import { nameOf } from "#lib/access/name.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { kindName } from "#lib/catalog/kindnames.ts";
  import { capital } from "#lib/format.ts";
  import { title } from "#lib/i18n/gen/activity.ts";
  import * as m from "#lib/i18n/gen/activity-details.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { atText } from "#lib/jobs/when.ts";
  import { approve, decline, requestsKey, requestsQuery, type AccessRequest } from "#lib/requests/queries.ts";
  import { meQuery } from "#lib/session.ts";
  import { askedLevel, kindOf, requestLevels, verbsOf, type Level } from "#lib/share/levels.ts";
  import { levelWord, pageOf } from "#lib/share/words.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import Details from "#lib/frame/RowDetails.svelte";
  import { requestStands } from "./rows.ts";

  let { ws, id, phone, list, close }: { ws: string; id: string; phone: boolean; list: string; close: () => void } =
    $props();

  const client = useQueryClient();
  const me = createQuery(() => meQuery());
  const requests = createInfiniteQuery(() => requestsQuery(ws));
  const listed = $derived(requests.data?.pages.flatMap((p) => p.items).find((x) => x.id === id));
  /** The request this person answered, as it was then: their list does not have it any more. `read` is there when the
   *  answer was refused and the list could not say whether the request is still open: when the list had been read last
   *  as the refusal came. Any other request that left the list, and this one for another person, is not shown. */
  let answered = $state.raw<{ request: AccessRequest; by: string; read?: number }>();
  const own = $derived(answered && answered.by === me.data?.id ? answered : undefined);
  // A read that is older than the answer must not open the request again. A later version may: the person who asked can
  // change an open request, and then only what it asks for now may be given. After a refusal nothing was answered here:
  // what is read from then on counts, also at the same version.
  const older = $derived(
    own &&
      listed?.state === "open" &&
      listed.version <= own.request.version &&
      !(own.read !== undefined && requests.dataUpdatedAt > own.read),
  );
  const r = $derived(listed && !older ? listed : own?.request);
  const whole = $derived(
    requests.isSuccess && !requests.isFetching && !requests.hasNextPage && !requests.data.pages.at(-1)?.truncated,
  );
  $effect(() => {
    if (
      (!r || (own?.read !== undefined && !listed)) &&
      requests.isSuccess &&
      requests.hasNextPage &&
      !requests.isFetching &&
      !requests.isError
    )
      void requests.fetchNextPage();
  });
  // Once a later version was seen, the one answered is never offered again, also when a read does not reach the later one.
  $effect(() => {
    if (own && !older && listed?.state === "open") answered = undefined;
  });
  // Nobody answered it here, and the whole list does not have it: somebody else did, or this person may not see it any
  // more. Which of the two is not known, so nothing of it is shown, and the list alone says whether it comes back.
  // The same once a request that stayed open after a refusal is gone.
  $effect(() => {
    if (listed || !whole || (own?.read === undefined && !(refused && stayed))) return;
    answered = undefined;
    // What the refusal said can name the person who asked.
    answer.reset();
  });
  const looking = $derived(requests.isPending || requests.isFetching || requests.hasNextPage);

  const WANTS: Record<Level, (v: { name: string }) => string> = {
    view: m.verbView,
    edit: m.verbEdit,
    run: m.verbRun,
    use: m.verbUse,
    manage: m.verbManage,
  };
  const asks = $derived(r && askedLevel(r.object, r.verbs));
  const levels = $derived(r ? requestLevels(r.object) : []);
  /** The level asked for, if it may be given here; where it may not, the person who answers picks one. */
  const level = $derived(levels.find((l) => l === asks));
  const mustPick = $derived(levels.length > 0 && !level);
  const others = $derived(levels.filter((l) => l !== level));
  const page = $derived(r && pageOf(ws, kindOf(r.object), r.name));
  const mayAnswer = $derived(r?.state === "open" && me.data !== undefined && r.requester.id !== me.data.id);
  const time = (iso: string | null | undefined) => capital(atText(iso, Date.now(), locale()), locale());

  /** Set at once: `isPending` turns true a moment later, and a double click would answer twice. */
  let busy = false;
  /** The request was still open and in the list as its answer was refused. */
  let stayed = false;
  /** Whether the request is still open; not known when the list cannot be read, or not to its end. */
  async function openNow(request: string): Promise<boolean | undefined> {
    let read = await requests.refetch();
    for (;;) {
      if (read.isError || !read.data) return undefined;
      const { pages } = read.data;
      const now = pages.flatMap((p) => p.items).find((x) => x.id === request);
      if (now) return now.state === "open";
      const last = pages.at(-1);
      if (!last?.next_page_token) return last?.truncated ? undefined : false;
      read = await requests.fetchNextPage();
    }
  }
  type Answer = { request: AccessRequest; level: Level | undefined; yes: boolean; by: string };
  type Pages = InfiniteData<{ items: AccessRequest[] }, string>;
  const answer = createMutation(() => ({
    mutationFn: ({ request: q, level: given, yes }: Answer) =>
      yes ? approve(ws, q.id, given ? [...verbsOf(kindOf(q.object), given)] : q.verbs) : decline(ws, q.id),
    // The list can lose the request before the answer is back.
    onMutate: ({ request, by }: Answer) => (answered = { request, by }),
    onSuccess: async (given: AccessRequest, { request: q, yes, by }: Answer) => {
      // A read that began before the answer would bring the request back as open.
      await client.cancelQueries({ queryKey: requestsKey(ws) });
      // With the rights that were given, which may be others than those asked for.
      const now = { ...q, ...given };
      answered = { request: now, by };
      client.setQueryData<Pages>(
        requestsKey(ws),
        (old) =>
          old && {
            ...old,
            pages: old.pages.map((p) => ({ ...p, items: p.items.map((x) => (x.id === q.id ? now : x)) })),
          },
      );
      void client.invalidateQueries({ queryKey: requestsKey(ws) });
      if (yes) void client.invalidateQueries({ queryKey: ["w", ws, "grant"] });
    },
    onError: async (error: unknown, { request: q, by }: Answer, mine) => {
      const before = requests.dataUpdatedAt;
      // Somebody else has answered it, or the person who asked cannot be given anything now: the list knows which.
      const open = error instanceof ApiError && error.status === 409 ? await openNow(q.id) : true;
      if (answered !== mine) return;
      stayed = open === true && listed !== undefined;
      // Known either way: the list alone says whether it is there.
      answered = open === undefined ? { request: q, by, read: before } : undefined;
    },
    onSettled: () => {
      busy = false;
    },
  }));
  /** Why the answer was not taken, also once the request is gone; for the person who gave it only. */
  const refused = $derived(
    answer.isError && answer.variables.request.id === id && answer.variables.by === me.data?.id
      ? answer.error
      : undefined,
  );
  function send(yes: boolean, given?: Level) {
    const by = me.data?.id;
    if (busy || !r || !by || (yes && !given && mustPick)) return;
    busy = true;
    answer.mutate({ request: r, level: given, yes, by });
  }
</script>

{#snippet actions()}
  <button class="k-btn" type="button" disabled={answer.isPending} onclick={() => send(false)}>{m.decline()}</button>
  {#if !mustPick}
    <button class="k-btn k-btn--primary" type="button" disabled={answer.isPending} onclick={() => send(true, level)}>
      {m.give()}
    </button>
  {/if}
  {#if others.length > 0}
    <MoreMenu name={m.otherAccess()}>
      {#snippet items(shut)}
        {#each others as l (l)}
          <button
            role="menuitem"
            onclick={() => {
              shut();
              send(true, l);
            }}
          >
            {m.giveAs({ level: levelWord(l) })}
          </button>
        {/each}
      {/snippet}
    </MoreMenu>
  {/if}
{/snippet}

<Details back={title()} label={m.request()} {phone} {list} {close} actions={mayAnswer ? actions : undefined}>
  {#if r}
    <dl class="rd-set">
      <div>
        <dt>{m.who()}</dt>
        <dd>{nameOf(r.requester)}</dd>
      </div>
      <div>
        <!-- Once approved, the verbs are those given, which may be others than those asked for. -->
        <dt>{r.state === "approved" ? m.gotTo() : m.wantsTo()}</dt>
        <dd>
          {#if page}
            <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `pageOf` gives a path of this console -->
            <a href={page}>{(asks ? WANTS[asks] : m.verbOther)({ name: r.name })}</a>
          {:else}{(asks ? WANTS[asks] : m.verbOther)({ name: r.name })}{/if}
          <!-- A table and a schema can have the same name, and the right to a schema reaches further. -->
          <span class="muted">{kindName(kindOf(r.object))}</span>
          <!-- Rights that are no level have no word of ours: who answers must still see what they would give. -->
          {#if !asks}<span class="muted">{r.verbs.join(", ")}</span>{/if}
        </dd>
      </div>
      {#if r.message}<div>
          <dt>{m.why()}</dt>
          <dd>{r.message}</dd>
        </div>{/if}
      <div>
        <dt>{m.asked()}</dt>
        <dd>{time(r.created_at)}</dd>
      </div>
      {#if r.decided_by}<div>
          <dt>{m.answeredBy()}</dt>
          <dd>{nameOf(r.decided_by)}</dd>
        </div>{/if}
    </dl>
    <p role="status">
      {#if r.state !== "open" || !mayAnswer}{requestStands(r, me.data?.id)}{:else if mustPick}{m.mustPick()}{/if}
    </p>
  {:else if requests.isError}
    <ErrorState read error={requests.error} onRetry={() => void requests.refetch()} />
  {:else if looking}
    <Loading lines={4} />
  {:else}
    <Empty title={m.gone()} body={m.goneBody()} />
  {/if}
  {#if refused}<ErrorState error={refused} title={m.answerFailed()} />{/if}
</Details>
