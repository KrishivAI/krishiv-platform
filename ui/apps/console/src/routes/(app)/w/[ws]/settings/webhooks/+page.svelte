<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Webhooks, `/w/{ws}/settings/webhooks`, for the workspace's admins: the addresses this workspace's events are sent
     to, a form to make or change one, Pause, Resume and Delete, and the attempts to send to each. A new webhook's
     signing secret is shown once, above everything, until Done. A form is a dialog; one delivery list is open at a time. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import "#lib/webhooks/webhooks.css";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { isNotServed } from "#lib/frame/absence.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import * as m from "#lib/i18n/gen/webhooks.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Deliveries from "#lib/webhooks/Deliveries.svelte";
  import { type CreatedWebhook, notDone, stateOf, type Webhook, type WebhookChange } from "#lib/webhooks/model.ts";
  import { changeWebhook, deleteWebhook, webhooksKey, webhooksQuery } from "#lib/webhooks/queries.ts";
  import SigningSecret from "#lib/webhooks/SigningSecret.svelte";
  import WebhookForm from "#lib/webhooks/WebhookForm.svelte";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  $effect(() => getLive()?.watch(["webhook.create", "webhook.update", "webhook.delete"]));

  const caps = createQuery(() => capabilitiesQuery(ws));
  // A server that does not serve the report (404) names nothing: the page asks for itself.
  const allowed = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("settings") ?? false));
  const me = createQuery(() => meQuery());
  const list = createInfiniteQuery(() => ({ ...webhooksQuery(ws), enabled: allowed }));
  const webhooks = $derived((list.data?.pages ?? []).flatMap((p) => p.items));

  type Open = { form: "create" } | { form: "edit" | "deliveries"; webhook: Webhook };
  let open = $state.raw<Open | undefined>();
  let said = $state("");
  let refused = $state("");
  // Each stays until its own Done: making a second webhook must not take the first one's secret away.
  let made = $state.raw<{ id: string; name: string; secret: string }[]>([]);
  let opener: HTMLElement | undefined;
  let newButton: HTMLButtonElement | undefined = $state();

  // From a menu, which has given the focus back to its button: that is where the focus returns.
  function show(next: Open) {
    opener = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
    said = refused = "";
    open = next;
  }
  async function close() {
    open = undefined;
    await tick();
    (opener?.isConnected ? opener : newButton)?.focus();
  }
  const reread = () => client.invalidateQueries({ queryKey: webhooksKey(ws) });
  // A save can finish after its form was replaced by another: that one keeps its draft.
  const closing = (which: Open) => (open === which ? close() : undefined);
  async function saved(text: string, which: Open) {
    said = text;
    await Promise.all([closing(which), reread()]);
  }
  async function created(w: CreatedWebhook, which: Open) {
    if (open === which) open = undefined;
    said = refused = "";
    made = [{ id: w.id, name: w.name, secret: w.signing_secret }, ...made];
    await reread();
  }
  function done(id: string) {
    made = made.filter((s) => s.id !== id);
    newButton?.focus();
  }
  async function current(id: string): Promise<Webhook | undefined> {
    // A failed read answers the data held from before: that is not the current version.
    const { data, error } = await list.refetch();
    if (error) throw error;
    return data?.pages.flatMap((p) => p.items).find((w) => w.id === id);
  }

  const turn = createMutation(() => ({
    mutationFn: ({ w, to }: { w: Webhook; to: WebhookChange; text: string }) => changeWebhook(ws, w, to),
    onSuccess: (_: Webhook, { text }: { text: string }) => {
      said = text;
      return reread();
    },
    onError: (error: unknown, { w }: { w: Webhook }) => {
      refused = notDone(error, w.name);
      return reread();
    },
  }));
  function set(w: Webhook, to: WebhookChange, text: string) {
    if (turn.isPending) return;
    said = refused = "";
    turn.mutate({ w, to, text });
  }

  let doomed = $state.raw<Webhook | undefined>();
  let asking = $state(false);
  const remove = createMutation(() => ({
    mutationFn: (w: Webhook) => deleteWebhook(ws, w),
    onSuccess: (_: void, w: Webhook) => gone(w),
    onError: (error: unknown, w: Webhook) => {
      // Someone else deleted it first: what was asked for is done.
      if (error instanceof ApiError && error.status === 404) return gone(w);
      asking = false;
      refused = notDone(error, w.name);
      return reread();
    },
  }));
  async function gone(w: Webhook) {
    asking = false;
    if (open && open.form !== "create" && open.webhook.id === w.id) open = undefined;
    made = made.filter((s) => s.id !== w.id);
    said = m.deleted({ name: w.name });
    await reread();
    newButton?.focus();
  }
  function ask(w: Webhook) {
    said = refused = "";
    doomed = w;
    asking = true;
  }
</script>

<svelte:head>
  <title>{caps.isSuccess && !allowed ? st.notFoundTitle() : m.title()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if caps.isPending}
    <Loading lines={5} />
  {:else if !allowed}
    <div class="k-page-head"><h1>{st.notFoundTitle()}</h1></div>
    <Empty title={st.notFoundTitle()} body={st.notFoundBody()} icon="sliders">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else}
    <PageHead
      title={m.title()}
      help={m.help()}
      back={{ href: resolve("/(app)/w/[ws]/settings", { ws }), label: m.backToSettings() }}
    >
      {#snippet actions()}
        <button
          class="k-btn k-btn--primary"
          type="button"
          bind:this={newButton}
          onclick={() => show({ form: "create" })}
        >
          <Icon name="plus" />
          {m.newWebhook()}
        </button>
      {/snippet}
    </PageHead>

    {#each made as s (s.id)}<SigningSecret name={s.name} secret={s.secret} ondone={() => done(s.id)} />{/each}
    <div role="status">
      {#if said}<div class="k-callout k-callout--ok">
          <Icon name="check" />
          <p>{said}</p>
        </div>{/if}
    </div>
    {#if refused}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <p>{refused}</p>
      </div>
    {/if}

    {#key open}
      {#if open?.form === "deliveries"}
        {@const which = open}
        <Deliveries {ws} webhook={open.webhook} onclose={() => closing(which)} />
      {:else if open}
        {@const which = open}
        {@const webhook = open.form === "edit" ? open.webhook : undefined}
        <WebhookForm
          {ws}
          {webhook}
          current={webhook && (() => current(webhook.id))}
          onclose={() => closing(which)}
          oncreated={(w) => created(w, which)}
          onsaved={(text) => saved(text, which)}
        />
      {/if}
    {/key}

    {#if list.isPending}
      <Loading lines={4} />
    {:else if list.isError && !list.isFetchNextPageError && webhooks.length === 0}
      <ErrorState error={list.error} read onRetry={() => list.refetch()} />
    {:else if webhooks.length === 0}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="bell" />
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--cards wh-table">
          <thead>
            <tr>
              <th>{m.colName()}</th>
              <th>{m.colEvents()}</th>
              <th>{m.colState()}</th>
              <th>{m.colActions()}</th>
            </tr>
          </thead>
          <tbody>
            {#each webhooks as w (w.id)}
              {@const state = stateOf(w)}
              <tr>
                <td class="lead" data-label={m.colName()}>{w.name}<span class="wh-type mono">{w.url}</span></td>
                <td data-label={m.colEvents()}>
                  <div>
                    {#each w.events as type (type)}<span class="wh-type mono">{type}</span>{/each}
                  </div>
                </td>
                <td data-label={m.colState()}>
                  <div>
                    <span class="k-badge {state.badge}">{state.text}</span>
                    {#if state.why}<span class="wh-why">{state.why}</span>{/if}
                  </div>
                </td>
                <td data-label={m.colActions()}>
                  <MoreMenu name={w.name}>
                    {#snippet items(close)}
                      <button
                        type="button"
                        role="menuitem"
                        onclick={() => {
                          close();
                          show({ form: "deliveries", webhook: w });
                        }}
                      >
                        {m.deliveries()}
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        onclick={() => {
                          close();
                          show({ form: "edit", webhook: w });
                        }}
                      >
                        {m.edit()}
                      </button>
                      {#if w.state === "active"}
                        <button
                          type="button"
                          role="menuitem"
                          onclick={() => {
                            close();
                            set(w, { state: "paused" }, m.paused({ name: w.name }));
                          }}
                        >
                          {m.pause()}
                        </button>
                      {:else if w.state_reason === "owner_gone"}
                        {#if me.data}
                          {@const owner = me.data.id}
                          <button
                            type="button"
                            role="menuitem"
                            onclick={() => {
                              close();
                              set(w, { owner, state: "active" }, m.takenOver({ name: w.name }));
                            }}
                          >
                            {m.takeOver()}
                          </button>
                        {/if}
                      {:else}
                        <button
                          type="button"
                          role="menuitem"
                          onclick={() => {
                            close();
                            set(w, { state: "active" }, m.resumed({ name: w.name }));
                          }}
                        >
                          {m.resume()}
                        </button>
                      {/if}
                      <button
                        type="button"
                        role="menuitem"
                        class="danger"
                        onclick={() => {
                          close();
                          ask(w);
                        }}
                      >
                        {m.remove()}
                      </button>
                    {/snippet}
                  </MoreMenu>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <More {list} label={m.more()} />
    {/if}
  {/if}
</div>

<Confirm
  bind:open={asking}
  title={m.deleteTitle({ name: doomed?.name ?? "" })}
  action={m.remove()}
  danger
  busy={remove.isPending}
  typed={doomed?.name}
  typedLabel={m.deleteTyped({ name: doomed?.name ?? "" })}
  onconfirm={() => doomed && remove.mutate(doomed)}
>
  <p>{m.deleteBody()}</p>
</Confirm>
