<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One feature flag, `/org/flags/{flag}`: its default and description, Archive and Restore, and the values set for
     the organization or a workspace, each with an optional end. Every change sends the version it was based on; a
     `412` says someone else changed the flag, reads it again and keeps what was typed. A flag the server no longer
     declares can only be removed. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import type EndField from "#lib/access/EndField.svelte";
  import { ended, endText } from "#lib/access/ends.ts";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { objectHistory, searchOf } from "#lib/audit/search.ts";
  import {
    carried,
    changes,
    type Flag,
    FLAG_EVENTS,
    flagQuery,
    type FlagRule,
    type FlagUpdate,
    type FlagValue,
    placeOf,
    refreshFlags,
    stateOf,
    stateWord,
    valuesOf,
    valueWord,
  } from "#lib/flags/model.ts";
  import { organizationQuery } from "#lib/frame/organization.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/flags.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import "#lib/people/people.css";
  import { keys } from "#lib/query.ts";
  import { workspacesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const key = $derived(page.params.flag ?? "");
  const one = createQuery(() => flagQuery(key));
  const organization = createQuery(organizationQuery);
  const workspaces = createQuery(workspacesQuery);
  const client = useQueryClient();
  const id = $props.id();
  const back = { href: resolve("/(app)/org/flags"), label: m.title() };
  $effect(() => getLive()?.watch(FLAG_EVENTS));

  const f = $derived(one.data);
  const status = $derived(one.error instanceof ApiError ? one.error.status : undefined);
  const shipped = $derived(valueWord(f?.declared_default ?? false));
  // The only workspace has no name on any page.
  const names = $derived(
    (workspaces.data?.items ?? []).map(({ id, name }) => ({ id, name: severalWorkspaces() ? name : m.theWorkspace() })),
  );
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // One form at a time: the default and the description, or one place's value. `base` is the flag as it was when the
  // form opened, so a change made meanwhile by someone else is refused and not written over.
  type Form = { kind: "edit" } | { kind: "rule"; rule?: FlagRule };
  let form = $state<Form | undefined>();
  let base = $state<Flag | undefined>();
  let chosen = $state<FlagValue | null>(null);
  let description = $state("");
  let place = $state("");
  let descriptionError = $state("");
  let endField: EndField | undefined = $state();
  let done = $state("");
  let stale = $state(false);
  // Each opening of a form has its own number; a save closes only the form it was sent from.
  let opened = $state(0);

  type Change =
    | { kind: "update"; update: FlagUpdate }
    | { kind: "set"; scope: string; scopeId: string; value: FlagValue; end: string | null }
    | { kind: "clear"; rule: FlagRule }
    | { kind: "remove" };
  type Sent = { flag: Flag; change: Change; said: string; form?: number };

  async function send({ flag, change }: Sent): Promise<Flag | undefined> {
    const header = ifMatch(flag.version);
    if (change.kind === "update") {
      const params = { path: { flag: flag.key }, header };
      return body(await api.PATCH("/api/v1/org/flags/{flag}", { params, body: change.update }));
    }
    if (change.kind === "remove") {
      await api.DELETE("/api/v1/org/flags/{flag}", { params: { path: { flag: flag.key }, header } });
      return undefined;
    }
    if (change.kind === "clear") {
      const path = { flag: flag.key, scope: change.rule.scope, scope_id: change.rule.scope_id };
      await api.DELETE("/api/v1/org/flags/{flag}/rules/{scope}/{scope_id}", { params: { path, header } });
      return undefined;
    }
    const path = { flag: flag.key, scope: change.scope, scope_id: change.scopeId };
    return body(
      await api.PUT("/api/v1/org/flags/{flag}/rules/{scope}/{scope_id}", {
        params: { path, header },
        body: { value: change.value, expires_at: change.end },
      }),
    );
  }

  const write = createMutation(() => ({
    mutationFn: send,
    onMutate: () => {
      stale = false;
      done = "";
    },
    onSuccess: async (updated: Flag | undefined, { flag, change, said, form: from }: Sent) => {
      if (change.kind === "remove") {
        client.removeQueries({ queryKey: keys.flag(flag.key) });
        if (key === flag.key) await goto(resolve("/(app)/org/flags"));
        return;
      }
      if (updated) client.setQueryData(keys.flag(flag.key), updated);
      if (key !== flag.key) return;
      if (from === opened) form = undefined;
      done = said;
    },
    onError: async (error: unknown, { flag }: Sent) => {
      if (!(error instanceof ApiError && error.status === 412) || key !== flag.key) return;
      stale = true;
      try {
        const fresh = await client.fetchQuery({ ...flagQuery(flag.key), staleTime: 0 });
        if (base?.key === fresh.key) rebase(base, fresh);
      } catch {
        // Not read again: the next save sends the old version and is refused the same way.
      }
    },
    // Awaited, so the buttons stay off until the version the next change needs is read.
    onSettled: () => refreshFlags(client),
  }));

  /** The open form on the flag as it is now: a field left alone follows it, and what was typed stays. */
  function rebase(from: Flag, fresh: Flag) {
    base = fresh;
    if (form?.kind === "edit") {
      chosen = carried(chosen, from.default ?? null, fresh.default ?? null);
      description = carried(description, from.description ?? "", fresh.description ?? "");
    } else if (form) {
      // A place that got its value meanwhile is no longer one to choose: the form changes that value. One whose value
      // was removed is one to choose again: the form sets a value there, and closes if the place is gone too.
      const at = form.rule?.scope_id ?? place;
      const rule = fresh.rules.find((r) => r.scope_id === at);
      if (!rule) {
        if (!form.rule) return;
        form = places.some((p) => p.id === at) ? { kind: "rule" } : undefined;
        place = at;
        return;
      }
      if (form.rule) chosen = carried(chosen, form.rule.value, rule.value);
      form = { kind: "rule", rule };
    }
  }

  function open(next: Form) {
    if (!f) return;
    base = f;
    form = next;
    opened += 1;
    stale = false;
    done = "";
    descriptionError = "";
    write.reset();
    if (next.kind === "edit") {
      chosen = f.default ?? null;
      description = f.description ?? "";
    } else {
      chosen = next.rule?.value ?? valuesOf(f)[0] ?? null;
      place = next.rule?.scope_id ?? places[0]?.id ?? "";
    }
  }

  /** Where a value can still be set: a place that has one is changed in its own row. An open form keeps the places it
   * was opened with. */
  const places = $derived.by(() => {
    const taken = new Set(((form?.kind === "rule" ? base : f)?.rules ?? []).map((r) => r.scope_id));
    const org = organization.data ? [{ id: organization.data.id, name: m.wholeOrganization(), scope: "org" }] : [];
    return [...org, ...names.map((w) => ({ id: w.id, name: w.name, scope: "workspace" }))].filter(
      (p) => !taken.has(p.id),
    );
  });
  const placesError = $derived(workspaces.error ?? organization.error);

  function submit() {
    const from = base;
    if (!from || !form) return;
    if (form.kind === "edit") {
      descriptionError = [...description.trim()].length > 500 ? m.descriptionLong() : "";
      if (descriptionError) return;
      const update = changes(from, chosen, description);
      if (!update) form = undefined;
      else
        write.mutate({
          flag: from,
          change: { kind: "update", update },
          said: m.saved({ flag: from.key }),
          form: opened,
        });
      return;
    }
    const at = form.rule
      ? { scope: form.rule.scope, id: form.rule.scope_id, name: placeOf(form.rule, names) }
      : places.find((p) => p.id === place);
    const end = endField?.read();
    if (!at || end === undefined || chosen === null) return;
    write.mutate({
      flag: from,
      change: { kind: "set", scope: at.scope, scopeId: at.id, value: chosen, end },
      said: m.ruleSet({ flag: from.key, value: valueWord(chosen), place: at.name }),
      form: opened,
    });
  }

  // What asks first: Archive, Remove flag, and Remove on a place's value.
  let archiving = $state(false);
  let removing = $state(false);
  let clearing = $state(false);
  let cleared = $state<FlagRule | undefined>();
  // The flag as it was when the question was asked: a change made while it is open is refused, not written over.
  let asked = $state<Flag | undefined>();
  const confirm = () => import("#lib/computes/Confirm.svelte");
  const forms = async () => {
    const [ui, end] = await Promise.all([import("#lib/ui/forms.ts"), import("#lib/access/EndField.svelte")]);
    return { default: { ...ui.default, EndField: end.default } };
  };

  function act(flag: Flag | undefined, change: Change, said: string) {
    archiving = removing = clearing = false;
    if (flag) write.mutate({ flag, change, said });
  }

  /** Closing a form's dialog leaves the form; what was typed goes with it. */
  function shown(kind: Form["kind"], on: boolean) {
    if (!on && form?.kind === kind) form = undefined;
  }

  // Another flag's page (same route, no remount): nothing of the one left carries over.
  let holder = untrack(() => key);
  $effect(() => {
    if (key === holder) return;
    holder = key;
    form = base = cleared = asked = undefined;
    done = "";
    stale = archiving = removing = clearing = false;
    untrack(() => write.reset());
  });
</script>

{#snippet problem(flag: Flag)}
  {#if stale}
    <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{m.stale({ flag: flag.key })}</div>
  {:else if write.isError}
    <ErrorState error={write.error} title={m.failed({ flag: flag.key, reason: reason(write.error) })} />
  {/if}
{/snippet}

<svelte:head>
  <title>{f?.key ?? m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if status === 404}
    <PageHead title={m.notFoundTitle()} {back} />
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="code" heading={2}>
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/flags")}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if status === 403}
    <PageHead title={m.title()} {back} />
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" heading={2} />
  {:else if one.isError && !f}
    <PageHead title={m.title()} {back} />
    <ErrorState read error={one.error} onRetry={() => one.refetch()} />
  {:else if !f}
    <PageHead title={m.title()} {back} />
    <Loading lines={5} />
  {:else}
    {@const state = stateOf(f)}
    <PageHead title={f.key} {back}>
      {#snippet badge()}
        <span class="k-badge {state === 'active' ? 'k-badge--ok' : 'k-badge--nodot'}">{stateWord(state)}</span>
      {/snippet}
      {#snippet actions()}
        {#if state !== "undeclared" && places.length > 0}
          <button class="k-btn k-btn--primary" disabled={write.isPending} onclick={() => open({ kind: "rule" })}>
            <Icon name="plus" />{m.setValue()}
          </button>
        {/if}
        <MoreMenu name={f.key}>
          {#snippet items(close)}
            {@const item = (run: () => void) => () => {
              close();
              run();
            }}
            {@const past = resolve("/(app)/org/audit") + searchOf(objectHistory("flag", f.key))}
            <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolve() with the query string behind it -->
            <a role="menuitem" href={past} onclick={close}>{m.history()}</a>
            {#if state === "undeclared"}
              <button
                type="button"
                role="menuitem"
                class="danger"
                disabled={write.isPending}
                onclick={item(() => {
                  asked = f;
                  removing = true;
                })}
              >
                {m.remove()}
              </button>
            {:else if state === "archived"}
              <button
                type="button"
                role="menuitem"
                disabled={write.isPending}
                onclick={item(() =>
                  act(f, { kind: "update", update: { state: "active" } }, m.restored({ flag: f.key })),
                )}
              >
                {m.restore()}
              </button>
            {:else}
              <button
                type="button"
                role="menuitem"
                disabled={write.isPending}
                onclick={item(() => {
                  asked = f;
                  archiving = true;
                })}
              >
                {m.archive()}
              </button>
            {/if}
          {/snippet}
        </MoreMenu>
      {/snippet}
    </PageHead>

    {#if one.isError}<ErrorState error={one.error} onRetry={() => one.refetch()} />{/if}
    {#if state !== "active"}
      <div class="k-callout k-callout--plain">
        <Icon name="info" />{state === "archived" ? m.archivedNote({ value: shipped }) : m.undeclaredNote()}
      </div>
    {/if}
    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}
    {#if !form}{@render problem(f)}{/if}

    <section class="k-panel p-section" aria-labelledby="{id}-a">
      <div class="k-panel-head">
        <h2 id="{id}-a">{m.about()}</h2>
        {#if state !== "undeclared"}
          <button class="k-btn k-btn--sm" disabled={write.isPending} onclick={() => open({ kind: "edit" })}>
            {m.edit()}
          </button>
        {/if}
      </div>
      <div class="k-panel-body">
        <dl class="kv">
          <dt>{m.description()}</dt>
          <dd>{f.description ?? m.noDescription()}</dd>
          {#if state !== "undeclared"}
            <dt>{m.defaultValue()}</dt>
            <dd>{f.default == null ? m.asShipped({ value: shipped }) : valueWord(f.default)}</dd>
            {#if f.default != null}
              <dt>{m.shippedDefault()}</dt>
              <dd>{shipped}</dd>
            {/if}
            <dt>{m.console()}</dt>
            <dd>{f.client_visible ? m.consoleYes() : m.consoleNo()}</dd>
          {/if}
        </dl>
      </div>
    </section>

    <section class="k-panel p-section" aria-labelledby="{id}-r">
      <div class="k-panel-head">
        <h2 id="{id}-r">{m.rules()}</h2>
        <HelpTip topic={m.rules()} help={m.rulesHelp()} />
      </div>
      {#if placesError || f.rules.length === 0}
        <div class="k-panel-body stack">
          {#if placesError}
            <ErrorState
              error={placesError}
              title={m.placesFailed({ reason: reason(placesError) })}
              onRetry={() => Promise.all([workspaces.refetch(), organization.refetch()])}
            />
          {/if}
          {#if f.rules.length === 0}
            <p>{m.rulesEmpty()}</p>
          {/if}
        </div>
      {/if}
      {#if f.rules.length > 0}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div
          class="k-grid-wrap k-grid-wrap--bare"
          tabindex="0"
          role="region"
          aria-label={m.rulesLabel({ flag: f.key })}
        >
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th>{m.colPlace()}</th>
                <th>{m.colValue()}</th>
                <th>{m.colEnds()}</th>
                {#if state !== "undeclared"}<th><span class="sr-only">{m.colActions()}</span></th>{/if}
              </tr>
            </thead>
            <tbody>
              {#each f.rules as r (r.scope_id)}
                {@const where = placeOf(r, names)}
                <tr>
                  <td class="lead" data-label={m.colPlace()}>{where}</td>
                  <td data-label={m.colValue()}>{valueWord(r.value)}</td>
                  <td data-label={m.colEnds()}>
                    {#if !r.expires_at}{m.noEnd()}
                    {:else if ended(r.expires_at, Date.now())}{m.endedAt({ when: endText(r.expires_at) })}
                    {:else}{endText(r.expires_at)}{/if}
                  </td>
                  {#if state !== "undeclared"}
                    <td data-label={m.colActions()}>
                      <MoreMenu name={where}>
                        {#snippet items(close)}
                          <button
                            type="button"
                            role="menuitem"
                            disabled={write.isPending}
                            onclick={() => {
                              close();
                              open({ kind: "rule", rule: r });
                            }}
                          >
                            {m.change()}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            class="danger"
                            disabled={write.isPending}
                            onclick={() => {
                              close();
                              asked = f;
                              cleared = r;
                              clearing = true;
                            }}
                          >
                            {m.clear()}
                          </button>
                        {/snippet}
                      </MoreMenu>
                    </td>
                  {/if}
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    {#if opened > 0}
      <!-- Loaded when the form is first opened; it then stays, with what was typed. -->
      <Lazy load={forms}>
        {#snippet children(ui)}
          <ui.FormDialog
            bind:open={() => form?.kind === "edit", (on) => shown("edit", on)}
            title={m.edit()}
            action={m.save()}
            busy={write.isPending}
            onsubmit={submit}
          >
            {#snippet notice()}{@render problem(f)}{/snippet}
            <ui.Field label={m.defaultValue()} help={m.defaultHelp()}>
              {#snippet control(at)}
                <span class="k-select-wrap">
                  <select class="k-select" {...at} bind:value={chosen}>
                    <option value={null}>{m.asShipped({ value: shipped })}</option>
                    {#each valuesOf(f) as v (v)}<option value={v}>{valueWord(v)}</option>{/each}
                  </select>
                  <Icon name="cd" small />
                </span>
              {/snippet}
            </ui.Field>
            <ui.Field label={m.description()} help={m.descriptionHelp()} error={descriptionError}>
              {#snippet control(at)}
                <textarea class="k-input" rows="3" {...at} bind:value={description}></textarea>
              {/snippet}
            </ui.Field>
          </ui.FormDialog>

          {@const rule = form?.kind === "rule" ? form.rule : undefined}
          <ui.FormDialog
            bind:open={() => form?.kind === "rule", (on) => shown("rule", on)}
            title={rule ? m.changeTitle({ place: placeOf(rule, names) }) : m.setTitle()}
            action={m.save()}
            busy={write.isPending}
            onsubmit={submit}
          >
            {#snippet notice()}{@render problem(f)}{/snippet}
            {#if !rule}
              <ui.Field label={m.place()}>
                {#snippet control(at)}
                  <span class="k-select-wrap">
                    <select class="k-select" {...at} bind:value={place}>
                      {#each places as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
                    </select>
                    <Icon name="cd" small />
                  </span>
                {/snippet}
              </ui.Field>
            {/if}
            <ui.Field label={m.value()}>
              {#snippet control(at)}
                <span class="k-select-wrap">
                  <select class="k-select" {...at} bind:value={chosen}>
                    {#each valuesOf(f) as v (v)}<option value={v}>{valueWord(v)}</option>{/each}
                  </select>
                  <Icon name="cd" small />
                </span>
              {/snippet}
            </ui.Field>
            {#key opened}
              <ui.EndField bind:this={endField} initial={rule?.expires_at ?? undefined} help={m.endHelp} />
            {/key}
          </ui.FormDialog>
        {/snippet}
      </Lazy>{/if}

    {#if asked}
      {@const flag = asked}
      <!-- Loaded when a question is first asked, so the page does not carry the dialog. -->
      <Lazy load={confirm}>
        {#snippet children(Confirm)}
          <Confirm
            bind:open={archiving}
            title={m.archiveTitle({ flag: f.key })}
            action={m.archive()}
            onconfirm={() => act(flag, { kind: "update", update: { state: "archived" } }, m.archived({ flag: f.key }))}
          >
            <p>{m.archiveBody({ value: shipped })}</p>
          </Confirm>
          <Confirm
            bind:open={removing}
            title={m.removeTitle({ flag: f.key })}
            action={m.remove()}
            danger
            onconfirm={() => act(flag, { kind: "remove" }, "")}
          >
            <p>{m.removeBody()}</p>
          </Confirm>
          {#if cleared}
            {@const rule = cleared}
            {@const where = placeOf(rule, names)}
            <Confirm
              bind:open={clearing}
              title={m.clearTitle({ place: where })}
              action={m.clear()}
              danger
              onconfirm={() => act(flag, { kind: "clear", rule }, m.ruleCleared({ place: where }))}
            >
              <p>{m.clearBody()}</p>
            </Confirm>
          {/if}
        {/snippet}
      </Lazy>
    {/if}
  {/if}
</div>
