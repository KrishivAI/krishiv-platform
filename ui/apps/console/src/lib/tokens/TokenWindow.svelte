<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new token of a service account, and then its secret, shown once. The secret is kept nowhere but here: it goes
     when the window closes. `replaces` makes one that can do the same as another; the other keeps working. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as win from "#lib/i18n/gen/accountwindows.ts";
  import * as tk from "#lib/i18n/gen/tokens.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import CopyLink from "#lib/people/CopyLink.svelte";
  import { keys } from "#lib/query.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import { dayText } from "#lib/day.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import { defaultLifetime, lifetimeChoices, newTokenBody } from "./model.ts";
  import { type CreatedToken, type NewToken, serviceTokens, type Token, type TokenScope } from "#lib/tokens/sources.ts";

  let {
    account,
    replaces,
    ready,
    onclose,
  }: {
    account: { id: string; name: string };
    replaces?: Token | undefined;
    /** It is made already: only show it. */
    ready?: CreatedToken | undefined;
    onclose: () => void;
  } = $props();

  const client = useQueryClient();
  const me = createQuery(meQuery);
  const workspaces = createQuery(() => workspacesQuery());
  const max = $derived(me.data?.max_token_lifetime_days ?? 365);
  const choices = $derived(lifetimeChoices(max));
  const old = untrack(() => replaces);

  let made = $state.raw<CreatedToken | undefined>(untrack(() => ready));
  let formOpen = $state(untrack(() => !ready));
  let secretOpen = $state(untrack(() => ready !== undefined));
  let name = $state(old?.name ?? "");
  let scope = $state<TokenScope>(old?.scope ?? "read");
  // One workspace can be chosen here; a token for several others is made for all of its account's.
  let workspace = $state(old?.workspaces.length === 1 ? (old.workspaces[0] ?? "") : "");
  let days = $state<number | null>(untrack(() => defaultLifetime(max)));
  let wrong = $state(false);

  // A later `/me` (a changed organization maximum) can take the chosen lifetime away: fall back to the default.
  $effect(() => {
    if (!choices.includes(days)) days = defaultLifetime(max);
  });

  const create = createMutation(() => ({
    ...SECRET,
    mutationFn: (sent: NewToken) => serviceTokens(account.id).create(sent),
    onSuccess: (answer: CreatedToken) => {
      made = answer;
      // The secret is now only in `made`, which goes with the window.
      create.reset();
      formOpen = false;
      secretOpen = true;
    },
    // A refusal may be a lifetime past a maximum another admin lowered since `/me` was read: read it again, so the
    // choices are those the server allows now.
    onError: (error: unknown) => {
      if (error instanceof ApiError && error.status === 400)
        void client.invalidateQueries({ queryKey: keys.me(), exact: true });
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.serviceTokens(account.id) }),
  }));

  function submit() {
    wrong = name.trim() === "";
    if (wrong) return;
    const sent = newTokenBody(name, scope, workspace, days, Date.now());
    // The new one works where the old one did.
    if (old && old.workspaces.length > 1) sent.workspaces = old.workspaces;
    create.mutate(sent);
  }
  const lifeText = (count: number | null) => (count === null ? win.longest() : win.days({ count }));
</script>

<FormDialog
  bind:open={formOpen}
  look="window"
  title={old ? win.replaceTitle({ name: old.name }) : win.tokenFor({ name: account.name })}
  action={win.create()}
  busy={create.isPending}
  locked={create.isPending}
  onsubmit={submit}
  onclose={() => {
    if (!made) onclose();
  }}
>
  {#if old}
    <p>{win.replaceBody()}</p>
  {:else}
    <Field label={win.tokenName()} hint={win.tokenNameHelp()} error={wrong ? tk.nameRequired() : undefined}>
      {#snippet control(at)}
        <input class="k-input" {...at} bind:value={name} maxlength="255" autocomplete="off" spellcheck="false" />
      {/snippet}
    </Field>
    <Radios
      label={win.canDo()}
      options={[
        { value: "read", label: win.canDoRead() },
        { value: "run", label: win.canDoRun() },
        { value: "write", label: win.canDoWrite() },
      ]}
      bind:value={scope}
    />
    {#if severalWorkspaces()}
      <Field label={win.worksWhere()}>
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select class="k-select" {...at} bind:value={workspace}>
              <option value="">{win.everywhere()}</option>
              {#each workspaces.data?.items ?? [] as w (w.id)}<option value={w.id}>{w.name}</option>{/each}
            </select><Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
    {/if}
  {/if}
  <Field label={win.worksFor()} hint={me.data && max < 365 ? win.longestLine({ count: max }) : undefined}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={days}>
          {#each choices as c (c)}<option value={c}>{lifeText(c)}</option>{/each}
        </select><Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
  {#snippet notice()}{#if create.isError}<ErrorState error={create.error} title={win.tokenFailed()} />{/if}{/snippet}
</FormDialog>

<FormDialog
  bind:open={secretOpen}
  look="small"
  quiet
  other={null}
  title={win.tokenFor({ name: account.name })}
  action={win.done()}
  onsubmit={() => (secretOpen = false)}
  {onclose}
>
  {#if made}
    <p>{win.copyNow()}</p>
    <CopyLink url={made.secret} label={win.tokenFor({ name: account.name })} main />
    <p class="muted">
      {made.token.expires_at
        ? win.keep({ date: dayText(made.token.expires_at, Date.now(), locale(), timeZone()) })
        : win.keepAlways()}
    </p>
    {#if old}<p class="muted">{win.oldWorks()}</p>{/if}
  {/if}
</FormDialog>
