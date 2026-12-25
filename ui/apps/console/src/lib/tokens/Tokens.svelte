<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A holder's tokens: the once-shown secret, the form, the table with Revoke (asks once, names the
     token). The person's own are `/me/tokens`, a service principal's are on its page: the
     calls and the words that differ are props, and `head` places the heading and the New token button. The scope caps
     the token's grants; the lifetimes offered stop at the organization's longest (`token.max_days`). The secret is
     kept nowhere but here while it is shown: mount this in a `key` block on the holder where it
     can change. -->
<script lang="ts">
  import "#lib/tokens/tokens.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import type { Snippet } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { keys } from "#lib/query.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import * as m from "#lib/i18n/gen/tokens.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import {
    canText,
    type CreatedToken,
    defaultLifetime,
    expiry,
    lastUsedText,
    lifetimeChoices,
    type NewToken,
    newTokenBody,
    SCOPES,
    scopeWord,
    type Token,
    type TokenScope,
    type TokenSource,
    type TokenTexts,
  } from "#lib/tokens/model.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    source,
    texts,
    level = 2,
    head,
  }: {
    source: TokenSource;
    texts: TokenTexts;
    /** The form's heading level: one below the heading `head` shows. */
    level?: 2 | 3;
    /** `ready`: `/me` has answered; the lifetimes offered depend on its maximum, so New token waits for it. */
    head: Snippet<[{ open: () => void; formOpen: boolean; ready: boolean }]>;
  } = $props();

  const list = createQuery(() => source.query);
  const workspaces = createQuery(() => workspacesQuery());
  const me = createQuery(meQuery);
  // The organization's longest lifetime (`token.max_days`); 365 until `/me` answers.
  const max = $derived(me.data?.max_token_lifetime_days ?? 365);
  const choices = $derived(lifetimeChoices(max));
  const client = useQueryClient();
  const id = $props.id();

  const items = $derived(list.data ?? []);
  const names = $derived(new Map((workspaces.data?.items ?? []).map((w) => [w.id, w.name])));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const dateTime = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );

  // The form.
  let formOpen = $state(false);
  let name = $state("");
  let scope = $state<TokenScope>("read");
  let workspace = $state("");
  let days = $state<number | null>(null);
  let nameError = $state("");
  let nameInput: HTMLInputElement | undefined = $state();
  let created = $state<CreatedToken | undefined>();
  let copied = $state(false);

  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  const create = createMutation(() => ({
    ...SECRET,
    mutationFn: (sent: NewToken) => source.create(sent),
    onSuccess: (answer: CreatedToken) => {
      created = answer;
      // The secret is now only in `created`, which Done empties.
      create.reset();
      copied = false;
      formOpen = false;
      name = "";
      scope = "read";
      workspace = "";
    },
    // A refusal may be a lifetime past a maximum another admin lowered since `/me` was read (it follows no event on
    // this page's stream): read `/me` again, so the choices are those the server allows now.
    onError: (error: unknown) => {
      if (error instanceof ApiError && error.status === 400)
        void client.invalidateQueries({ queryKey: keys.me(), exact: true });
    },
    onSettled: () => client.invalidateQueries({ queryKey: source.query.queryKey }),
  }));

  function openForm() {
    created = undefined;
    revokedName = "";
    create.reset();
    days = defaultLifetime(max);
    formOpen = true;
    queueMicrotask(() => nameInput?.focus());
  }

  // A later `/me` (a changed organization maximum) can take the chosen lifetime away: fall back to the default.
  $effect(() => {
    if (formOpen && !choices.includes(days)) days = defaultLifetime(max);
  });

  // The clock the expiry column reads: a minute tick, so a token that expires while the page is open says so.
  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(tick);
  });

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (name.trim() === "") {
      nameError = m.nameRequired();
      nameInput?.focus();
      return;
    }
    nameError = "";
    create.mutate(newTokenBody(name, scope, workspace, days, Date.now()));
  }

  async function copy() {
    if (!created) return;
    try {
      await navigator.clipboard.writeText(created.secret);
      copied = true;
    } catch {
      // No clipboard (an insecure origin, a denied permission): the secret is on the page to select by hand.
    }
  }

  // Revoke: asks once, naming the token.
  let revoking = $state<Token | undefined>();
  let revokeOpen = $state(false);
  const confirm = () => import("#lib/computes/Confirm.svelte");
  let revokedName = $state("");
  let revokeError = $state<{ name: string; error: unknown } | undefined>();
  const revoke = createMutation(() => ({
    mutationFn: (t: Token) => source.revoke(t.id),
    onMutate: () => {
      revokeError = undefined;
      revokedName = "";
    },
    onSuccess: (_: void, t: Token) => {
      revokeOpen = false;
      revokedName = t.name;
    },
    onError: (error: unknown, t: Token) => {
      revokeOpen = false;
      revokeError = { name: t.name, error };
    },
    onSettled: () => client.invalidateQueries({ queryKey: source.query.queryKey }),
  }));

  function askRevoke(t: Token) {
    revoking = t;
    revokeOpen = true;
  }

  const lifetimeLabel = (d: number | null) => (d === null ? m.orgLongest() : m.days({ count: d }));
</script>

{@render head({ open: openForm, formOpen, ready: me.data !== undefined })}

{#if created}
  <div class="k-callout k-callout--ok t-secret" role="status">
    <Icon name="check" />
    <div class="stack">
      <p>{m.created({ name: created.token.name })}</p>
      <div class="t-secret-row">
        <input
          class="k-input mono"
          readonly
          value={created.secret}
          aria-label={m.secretLabel()}
          onfocus={(e) => e.currentTarget.select()}
        />
        <button class="k-btn" onclick={copy}>
          <Icon name={copied ? "check" : "copy"} />{copied ? m.copied() : m.copy()}
        </button>
        <button class="k-btn k-btn--ghost" onclick={() => (created = undefined)}>{m.done()}</button>
      </div>
    </div>
  </div>
{/if}

{#if revokedName}
  <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{m.revoked({ name: revokedName })}</div>
{/if}
{#if revokeError}
  <ErrorState
    error={revokeError.error}
    title={m.revokeFailed({ name: revokeError.name, reason: reason(revokeError.error) })}
  />
{/if}

{#if formOpen}
  <form class="k-card t-form stack" onsubmit={submit} aria-labelledby="{id}-f" novalidate>
    <svelte:element this={`h${level}`} id="{id}-f">{m.formTitle()}</svelte:element>
    {#if create.isError}
      <ErrorState error={create.error} title={m.createFailed({ reason: reason(create.error) })} />
    {/if}
    <div class="k-field" class:k-field--error={nameError}>
      <label for="{id}-name">{m.name()}</label>
      <input
        id="{id}-name"
        class="k-input mono"
        bind:this={nameInput}
        bind:value={name}
        autocomplete="off"
        spellcheck="false"
        maxlength="100"
        aria-invalid={nameError ? "true" : undefined}
        aria-describedby={nameError ? `${id}-name-e ${id}-name-h` : `${id}-name-h`}
      />
      <p class="help" id="{id}-name-h">{m.nameHelp()}</p>
      {#if nameError}<p class="k-field-msg" id="{id}-name-e">{nameError}</p>{/if}
    </div>
    <div class="k-field">
      <label for="{id}-scope">{m.scope()}</label>
      <select id="{id}-scope" class="k-select" bind:value={scope} aria-describedby="{id}-scope-h">
        {#each SCOPES as sc (sc)}<option value={sc}>{scopeWord(sc)}</option>{/each}
      </select>
      <p class="help" id="{id}-scope-h">{texts.scopeHelp}</p>
    </div>
    <div class="k-field">
      <label for="{id}-ws">{m.workspace()}</label>
      <select id="{id}-ws" class="k-select" bind:value={workspace}>
        <option value="">{texts.allWorkspaces}</option>
        {#each workspaces.data?.items ?? [] as w (w.id)}<option value={w.id}>{w.name}</option>{/each}
      </select>
    </div>
    <div class="k-field">
      <label for="{id}-days">{m.lifetime()}</label>
      <select id="{id}-days" class="k-select" bind:value={days}>
        {#each choices as d (d)}<option value={d}>{lifetimeLabel(d)}</option>{/each}
      </select>
    </div>
    <div class="t-form-actions">
      <button class="k-btn k-btn--primary" disabled={create.isPending}>
        {create.isPending ? m.creating() : m.create()}
      </button>
      <!-- Not while a token is being made: its secret would land after the form closed, or race a second one. -->
      <button type="button" class="k-btn" disabled={create.isPending} onclick={() => (formOpen = false)}>
        {m.cancel()}
      </button>
    </div>
  </form>
{/if}

{#if list.isPending}
  <Loading lines={3} />
{:else if list.isError}
  <ErrorState error={list.error} onRetry={() => list.refetch()} />
{:else if items.length === 0}
  <Empty title={texts.emptyTitle} body={texts.emptyBody} icon="key" />
{:else}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={texts.listLabel}>
    <table class="k-grid k-grid--cards">
      <thead>
        <tr>
          <th>{m.colName()}</th>
          <th>{m.colCan()}</th>
          <th>{m.colLastUsed()}</th>
          <th>{m.colExpires()}</th>
          <th><span class="sr-only">{m.colActions()}</span></th>
        </tr>
      </thead>
      <tbody>
        {#each items as t (t.id)}
          {@const ends = expiry(t.expires_at, now, date)}
          <tr>
            <td class="lead" data-label={m.colName()}>
              {t.name}
              <span class="t-prefix mono">{t.prefix}…</span>
              {#if t.kind === "cli"}<span class="k-badge k-badge--nodot">{m.kindCli()}</span>{/if}
            </td>
            <td class="t-wrap" data-label={m.colCan()}>{canText(t, names)}</td>
            <td class="t-wrap" data-label={m.colLastUsed()}>{lastUsedText(t, dateTime)}</td>
            <td data-label={m.colExpires()}>
              {#if ends.tone === "plain"}{ends.text}{:else}
                <span class="k-badge {ends.tone === 'soon' ? 'k-badge--warn' : 'k-badge--err'}">{ends.text}</span>
              {/if}
            </td>
            <td data-label={m.colActions()}>
              <button
                class="k-btn k-btn--sm"
                aria-label={m.revokeName({ name: t.name })}
                disabled={revoke.isPending}
                onclick={() => askRevoke(t)}
              >
                {m.revoke()}
              </button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}
{#if me.data}<p class="sub t-max">{texts.maxLine({ count: max })}</p>{/if}

{#if revoking}
  {@const t = revoking}
  <!-- Loaded when the question is first asked. -->
  <Lazy load={confirm}>
    {#snippet children(Confirm)}
      <Confirm
        bind:open={revokeOpen}
        title={m.revokeTitle({ name: t.name })}
        action={m.revoke()}
        danger
        busy={revoke.isPending}
        onconfirm={() => revoke.mutate(t)}
      >
        <p>{m.revokeBody()}</p>
      </Confirm>
    {/snippet}
  </Lazy>
{/if}
