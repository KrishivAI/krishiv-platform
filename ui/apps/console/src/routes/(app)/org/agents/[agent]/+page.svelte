<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One AI agent, a service account that somebody answers for: its role, who that is, what it does, how it signs in and
     what it can use. Suspending it ends its tokens; changing who answers for it ends its credentials too. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ownerOf, purposeProblem, reasonProblem, refusalText, softwareProblem } from "#lib/agents/model.ts";
  import {
    type Agent,
    AGENT_CREDENTIAL_EVENTS,
    AGENT_EVENTS,
    type AgentOwner,
    agentQuery,
    ownerName,
  } from "#lib/agents/queries.ts";
  import RoleRows from "#lib/agents/RoleRows.svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { objectHistory, searchOf } from "#lib/audit/search.ts";
  import * as w from "#lib/i18n/gen/accountpage.ts";
  import * as m from "#lib/i18n/gen/agents.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import { joined } from "#lib/settings/joined.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  // Loaded apart, to keep the page under its size budget.
  const credentials = () => import("#lib/agents/Credentials.svelte");
  const canUse = () => import("#lib/serviceprincipals/CanUse.svelte");
  const windows = () => import("#lib/agents/windows.ts");

  const agentId = $derived(page.params.agent ?? "");
  const back = { href: resolve("/(app)/org/service-principals"), label: w.back() };
  const one = createQuery(() => agentQuery(agentId));
  const client = useQueryClient();

  $effect(() => getLive()?.watch([...AGENT_EVENTS, ...AGENT_CREDENTIAL_EVENTS]));

  const a = $derived(one.data);
  const missing = $derived(one.error instanceof ApiError && one.error.status === 404);
  const forbidden = $derived(one.error instanceof ApiError && one.error.status === 403);
  const dateTime = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });
  // Until then a compute may still take a token the suspended agent holds.
  const tokensEnd = $derived(
    a?.state === "suspended" && a.tokens_end_at && Date.parse(a.tokens_end_at) > now
      ? dateTime.format(Date.parse(a.tokens_end_at))
      : "",
  );

  const seenNow = (el: HTMLElement) => el.scrollIntoView({ block: "center" });
  let done = $state("");
  // One form at a time. Each opening has its own number; a save carries the one it was sent from.
  let form = $state<"" | "change" | "owner">("");
  let opened = 0;
  // One of the windows was asked for: their code is loaded then.
  let asked = $state(false);

  function shown(kind: "change" | "owner", on: boolean) {
    if (!on && form === kind) form = "";
  }

  const refreshAll = () => client.invalidateQueries({ queryKey: keys.agentAll() });
  /** Nothing an earlier action answered stays beside a new one. */
  function clearAnswers() {
    done = "";
    removeStale = false;
    untrack(() => {
      if (!suspend.isPending) suspend.reset();
      if (!resume.isPending) resume.reset();
      if (!remove.isPending) remove.reset();
    });
  }

  // Change: purpose and software, based on the version read when the form opened (`base`). A 412 reads it again, shows
  // what was saved meanwhile and bases the typed text, which stays, on that read.
  let base = $state<Agent | undefined>();
  let purpose = $state("");
  let software = $state("");
  let wrong = $state({ purpose: "", software: "" });
  let stale = $state(false);
  type Change = { one: Agent; purpose: string; software: string; form: number };
  const change = createMutation(() => ({
    mutationFn: async ({ one, purpose, software }: Change) =>
      body(
        await api.PATCH("/api/v1/org/agents/{agent}", {
          params: { path: { agent: one.id }, header: ifMatch(one.version) },
          body: { purpose, software },
        }),
      ),
    onMutate: () => {
      stale = false;
    },
    onSuccess: (updated: Agent, sent: Change) => {
      client.setQueryData(keys.agent(updated.id), updated);
      // Only the form that sent it moves on to the saved version. A form opened again while the save was in flight
      // keeps the version it read: its purpose and software are drafts of that one, so sent on top of the saved one
      // they would undo it unseen; its save is refused instead (412) and shows what was saved.
      if (base?.id === updated.id && sent.form === opened) base = updated;
      if (agentId !== updated.id) return;
      if (sent.form === opened) form = "";
      done = m.changed({ name: updated.name });
    },
    onError: async (error: unknown, { one }: Change) => {
      if (!(error instanceof ApiError && error.status === 412) || agentId !== one.id) return;
      try {
        const fresh = await client.fetchQuery({ ...agentQuery(one.id), staleTime: 0 });
        if (base?.id === fresh.id) base = fresh;
      } catch {
        // Not read again: the next save sends the old version and is refused the same way.
      }
      if (agentId === one.id) stale = true;
    },
    onSettled: refreshAll,
  }));

  function openChange() {
    if (!a) return;
    clearAnswers();
    base = a;
    purpose = a.purpose;
    software = a.software ?? "";
    wrong = { purpose: "", software: "" };
    stale = false;
    change.reset();
    opened += 1;
    asked = true;
    form = "change";
  }

  function submitChange() {
    const from = base;
    if (!from) return;
    wrong = { purpose: purposeProblem(purpose) ?? "", software: softwareProblem(software) ?? "" };
    if (wrong.purpose || wrong.software) return;
    const next = { purpose: purpose.trim(), software: software.trim() };
    if (next.purpose === from.purpose && next.software === (from.software ?? "")) {
      form = "";
      return;
    }
    change.mutate({ one: from, ...next, form: opened });
  }

  // Change owner. The server ends the credentials with it.
  let owner = $state("");
  let ownerWrong = $state("");
  let ownerInput: HTMLSelectElement | undefined = $state();
  type Transfer = { one: Agent; owner: AgentOwner; form: number };
  const transfer = createMutation(() => ({
    mutationFn: async ({ one, owner }: Transfer) =>
      body(
        await api.POST("/api/v1/org/agents/{agent}:transfer", {
          params: { path: { agent: one.id } },
          body: { owner },
        }),
      ),
    onSuccess: (updated: Agent, sent: Transfer) => {
      client.setQueryData(keys.agent(updated.id), updated);
      if (agentId !== updated.id) return;
      if (sent.form === opened) form = "";
      done = m.transferred({ owner: ownerName(updated), name: updated.name });
    },
    onSettled: (_d: Agent | undefined, _e: Error | null, sent: Transfer) =>
      Promise.all([refreshAll(), client.invalidateQueries({ queryKey: keys.agentCredentials(sent.one.id) })]),
  }));

  // The field may load after the form opened.
  $effect(() => ownerInput?.focus());

  function openOwner() {
    clearAnswers();
    owner = "";
    ownerWrong = "";
    transfer.reset();
    opened += 1;
    asked = true;
    form = "owner";
  }

  function submitOwner() {
    if (!a) return;
    const to = ownerOf(owner);
    const same = to?.kind === a.owner.kind && to?.id === a.owner.id;
    ownerWrong = !to ? m.ownerRequired() : same ? m.transferSame({ owner: ownerName(a) }) : "";
    if (!to || ownerWrong) return;
    transfer.mutate({ one: a, owner: to, form: opened });
  }

  // Suspend asks once and takes a reason; resume acts at once.
  let suspendOpen = $state(false);
  let why = $state("");
  let whyWrong = $state("");
  let whyInput: HTMLInputElement | undefined = $state();
  const suspend = createMutation(() => ({
    mutationFn: async ({ one, reason }: { one: Agent; reason: string }) =>
      body(
        await api.POST("/api/v1/org/agents/{agent}:suspend", {
          params: { path: { agent: one.id } },
          body: reason ? { reason } : {},
        }),
      ),
    onSuccess: (updated: Agent) => {
      client.setQueryData(keys.agent(updated.id), updated);
      if (agentId === updated.id) done = m.suspended({ name: updated.name });
    },
    onSettled: (_d: Agent | undefined, _e: Error | null, sent: { one: Agent; reason: string }) => {
      if (agentId === sent.one.id) suspendOpen = false;
      return refreshAll();
    },
  }));

  function confirmSuspend() {
    if (!a) return;
    whyWrong = reasonProblem(why) ?? "";
    if (whyWrong) {
      whyInput?.focus();
      return;
    }
    suspend.mutate({ one: a, reason: why.trim() });
  }

  const resume = createMutation(() => ({
    mutationFn: async (one: Agent) =>
      body(await api.POST("/api/v1/org/agents/{agent}:resume", { params: { path: { agent: one.id } } })),
    onSuccess: (updated: Agent) => {
      client.setQueryData(keys.agent(updated.id), updated);
      if (agentId === updated.id) done = m.resumed({ name: updated.name });
    },
    onSettled: refreshAll,
  }));

  // Delete asks once, for the version shown when it asked: a refresh meanwhile does not change what is sent, so a
  // change since then is a 412, which says so and reads it again.
  let removeOpen = $state(false);
  let removing = $state<Agent | undefined>();
  let removeStale = $state(false);
  const remove = createMutation(() => ({
    mutationFn: async (one: Agent) => {
      await api.DELETE("/api/v1/org/agents/{agent}", {
        params: { path: { agent: one.id }, header: ifMatch(one.version) },
      });
    },
    onSuccess: async (_: void, one: Agent) => {
      client.removeQueries({ queryKey: keys.agent(one.id) });
      // Back to the list only from the deleted one's own page, not from another opened meanwhile: that one's
      // confirmation stays open too.
      if (agentId !== one.id) return;
      removeOpen = false;
      await goto(resolve("/(app)/org/service-principals"));
    },
    onError: (error: unknown, one: Agent) => {
      if (agentId !== one.id) return;
      removeOpen = false;
      if (error instanceof ApiError && error.status === 412) removeStale = true;
    },
    onSettled: refreshAll,
  }));

  // Another agent's page (same route, no remount): nothing of the one left carries over to it.
  let holder = untrack(() => agentId);
  $effect(() => {
    if (agentId === holder) return;
    holder = agentId;
    form = "";
    base = undefined;
    stale = false;
    done = "";
    suspendOpen = false;
    removeOpen = false;
    removing = undefined;
    removeStale = false;
    untrack(() => {
      change.reset();
      transfer.reset();
      suspend.reset();
      resume.reset();
      remove.reset();
    });
  });
</script>

<svelte:head>
  <title>{a?.name ?? w.back()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>

<div class="k-page">
  {#if missing}
    <PageHead title={m.missingTitle()} {back} />
    <Empty title={m.missingTitle()} body={m.missingBody()} icon="cpu" heading={2}>
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/service-principals")}>{w.toList()}</a>{/snippet}
    </Empty>
  {:else if forbidden}
    <PageHead title={w.back()} {back} />
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" heading={2} />
  {:else if one.isError && !a}
    <PageHead title={w.back()} {back} />
    <ErrorState error={one.error} onRetry={() => one.refetch()} />
  {:else if !a}
    <PageHead title={w.back()} {back} />
    <Loading lines={5} />
  {:else}
    <PageHead title={a.name} {back} lead={m.isAgent()}>
      {#snippet actions()}
        <MoreMenu name={a.name}>
          {#snippet items(close)}
            {@const item = (run: () => void) => () => {
              close();
              run();
            }}
            {@const past = resolve("/(app)/org/audit") + searchOf(objectHistory("agent", a.id))}
            <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolve() with the query string behind it -->
            <a role="menuitem" href={past} onclick={close}>{m.history()}</a>
            <button
              type="button"
              role="menuitem"
              class="danger"
              disabled={remove.isPending}
              onclick={item(() => {
                clearAnswers();
                removing = a;
                asked = true;
                removeOpen = true;
              })}
            >
              {m.remove()}
            </button>
          {/snippet}
        </MoreMenu>
      {/snippet}
    </PageHead>

    <!-- A later read that fails leaves the page as it is: a secret in a window is shown only once. -->
    {#if one.isError}
      <ErrorState error={one.error} onRetry={() => one.refetch()} />
    {/if}
    {#if done}
      <div class="k-callout k-callout--plain" role="status" {@attach seenNow}><Icon name="check" />{done}</div>
    {/if}
    {#if removeStale}
      <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{m.removeStale({ name: a.name })}</div>
    {:else if remove.isError}
      <ErrorState error={remove.error} title={m.removeFailed({ name: a.name, reason: refusalText(remove.error) })} />
    {/if}
    {#if suspend.isError}
      <ErrorState error={suspend.error} title={m.suspendFailed({ name: a.name, reason: refusalText(suspend.error) })} />
    {/if}
    {#if resume.isError}
      <ErrorState error={resume.error} title={m.resumeFailed({ name: a.name, reason: refusalText(resume.error) })} />
    {/if}

    {#if a.state === "suspended"}
      <div class="k-callout k-callout--warn">
        <Icon name="warn" />
        <div class="stack">
          <p>
            {a.suspended_as === "org_admin"
              ? m.suspendedByAdmin()
              : a.suspended_as === "owner"
                ? m.suspendedByOwner()
                : m.suspendedPlain()}
          </p>
          {#if a.suspension_reason}<p class="a-text">{m.suspendedReason({ reason: a.suspension_reason })}</p>{/if}
          {#if tokensEnd}<p>{m.tokensEnd({ time: tokensEnd })}</p>{/if}
        </div>
      </div>
    {/if}

    {#key a.id}
      <RoleRows who={a} onsaved={(text) => (done = text)} />
    {/key}
    <ul class="k-list k-list--facts a-more" aria-label={w.aboutIt()}>
      {#snippet changeOwner()}
        <button
          type="button"
          class="k-btn k-btn--ghost"
          aria-label={w.changeOwner()}
          disabled={change.isPending || transfer.isPending}
          onclick={openOwner}
        >
          {w.change()}
        </button>
      {/snippet}
      {#snippet changeDoes()}
        <button
          type="button"
          class="k-btn k-btn--ghost"
          aria-label={w.changeDoes()}
          disabled={change.isPending || transfer.isPending}
          onclick={openChange}
        >
          {w.change()}
        </button>
      {/snippet}
      <ListRow
        icon={a.owner.kind === "team" ? "users" : "user"}
        name={w.answers()}
        line={ownerName(a)}
        end={changeOwner}
      />
      <ListRow icon="cpu" name={w.does()} line={joined([a.purpose, a.software ?? ""])} end={changeDoes} />
    </ul>
    <Lazy load={credentials}>
      {#snippet children(Credentials)}
        {#key a.id}<Credentials agent={a} {now} />{/key}
      {/snippet}
    </Lazy>
    {#key a.id}
      <Lazy load={canUse}>
        {#snippet children(CanUse)}
          <CanUse who={{ id: a.id, name: a.name, kind: "agent" }} ongiven={(text) => (done = text)} />
        {/snippet}
      </Lazy>
    {/key}

    <section class="k-part">
      <ul class="k-list k-list--facts">
        {#snippet suspendIt()}
          <button
            type="button"
            class="k-btn k-btn--ghost"
            disabled={suspend.isPending}
            onclick={() => {
              clearAnswers();
              why = "";
              whyWrong = "";
              asked = true;
              suspendOpen = true;
            }}
          >
            {w.suspend()}
          </button>
        {/snippet}
        {#snippet resumeIt()}
          <button
            type="button"
            class="k-btn k-btn--ghost"
            disabled={resume.isPending}
            onclick={() => {
              clearAnswers();
              resume.mutate(a);
            }}
          >
            {w.resume()}
          </button>
        {/snippet}
        <ListRow
          icon="x"
          tone={a.state === "suspended" ? "warn" : undefined}
          name={a.state === "suspended" ? w.suspendedRow() : w.suspend()}
          line={a.state === "suspended" ? w.suspendedLine() : w.suspendLine()}
          end={a.state === "suspended" ? resumeIt : suspendIt}
        />
      </ul>
    </section>

    {#if asked}
      <Lazy load={windows}>
        {#snippet children(ui)}
          <ui.FormDialog
            bind:open={() => form === "change", (on) => shown("change", on)}
            title={m.changeTitle()}
            action={change.isPending ? m.saving() : m.save()}
            busy={change.isPending}
            onsubmit={submitChange}
          >
            {#snippet notice()}
              {#if stale}
                <div class="k-callout k-callout--warn" role="alert">
                  <Icon name="warn" />
                  <div class="stack">
                    <p>{m.changeStale({ name: a.name })}</p>
                    <p>{m.changeStaleNow({ purpose: base?.purpose ?? "", software: base?.software || m.none() })}</p>
                  </div>
                </div>
              {:else if change.isError}
                <ErrorState
                  error={change.error}
                  title={m.changeFailed({ name: a.name, reason: refusalText(change.error) })}
                />
              {/if}
            {/snippet}
            <ui.TextField bind:value={purpose} label={m.purposeLabel()} help={m.purposeHelp()} error={wrong.purpose} />
            <ui.TextField
              bind:value={software}
              label={m.softwareLabel()}
              help={m.softwareHelp()}
              error={wrong.software}
            />
          </ui.FormDialog>
          <ui.FormDialog
            bind:open={() => form === "owner", (on) => shown("owner", on)}
            title={m.transferTitle()}
            action={transfer.isPending ? m.transferring() : m.transfer()}
            busy={transfer.isPending}
            onsubmit={submitOwner}
          >
            {#snippet notice()}
              {#if transfer.isError}
                <ErrorState error={transfer.error} title={m.transferFailed({ reason: refusalText(transfer.error) })} />
              {/if}
            {/snippet}
            {#if form === "owner"}
              <ui.OwnerField bind:value={owner} bind:select={ownerInput} help={m.transferHelp()} error={ownerWrong} />
            {/if}
          </ui.FormDialog>
          <ui.Confirm
            bind:open={suspendOpen}
            title={m.suspendTitle({ name: a.name })}
            action={m.suspend()}
            danger
            busy={suspend.isPending}
            onconfirm={confirmSuspend}
          >
            <p>{m.suspendBody()}</p>
            <ui.TextField
              bind:value={why}
              bind:input={whyInput}
              label={m.reasonLabel()}
              help={m.reasonHelp()}
              error={whyWrong}
            />
          </ui.Confirm>
          <ui.Confirm
            bind:open={removeOpen}
            title={m.removeTitle({ name: (removing ?? a).name })}
            action={m.remove()}
            danger
            busy={remove.isPending}
            onconfirm={() => {
              if (removing) remove.mutate(removing);
            }}
          >
            <p>{m.removeBody()}</p>
          </ui.Confirm>
        {/snippet}
      </Lazy>{/if}
  {/if}
</div>

<style>
  /* One list with the role above it. */
  .a-more {
    border-top: 0;
  }
  .a-text {
    overflow-wrap: anywhere;
  }
</style>
