<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- My profile, `/me`: one column of the person's name and email, sign-in
     (password, authenticator app, recovery codes), passkeys (add, remove), the theme, and where they are signed in
     (sign out one, or everywhere). Removing the last second step the organization needs is the server's `409
     last_second_step`, said as such. The app and the codes show only where this release serves one-time codes
     (`#lib/auth/served.ts`). A person changes their own name, time zone and password; the address is the
     admin's (`PATCH /api/v1/me`, `password:change`). -->
<script lang="ts">
  import "#lib/profile/profile.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import { atOwnAddress } from "#lib/auth/address.ts";
  import { enrolPasskey } from "#lib/auth/ceremony.ts";
  import { signInError } from "#lib/auth/errors.ts";
  import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "#lib/auth/served.ts";
  import WrongAddress from "#lib/auth/WrongAddress.svelte";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { backTo } from "#lib/frame/back-to.ts";
  import * as auth from "#lib/i18n/gen/auth.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/profile.ts";
  import { locale, setTimeZone, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { resolve } from "$app/paths";
  import { consolePath, loadPart } from "#lib/nav.ts";
  import {
    type Credential,
    credentialsQuery,
    isLastSecondStep,
    ME_EVENTS,
    type Session,
    sessionsQuery,
    sortCredentials,
    sortSessions,
  } from "#lib/profile/model.ts";
  import type { Naming } from "#lib/profile/names.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { applyTheme, asTheme, type Theme, THEMES } from "#lib/theme.ts";
  import Field from "#lib/ui/Field.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  type Enrolled = components["schemas"]["Enrolled"];
  type Enrolment = components["schemas"]["TotpEnrolment"];
  type Me = components["schemas"]["Me"];
  type MePatch = components["schemas"]["MePatch"];

  const me = createQuery(meQuery);
  const workspaces = createQuery(workspacesQuery);
  /** The workspace whose usage page the person's own usage is read on. */
  const usageOf = $derived(backTo(workspaces.data));
  const credentials = createQuery(() => credentialsQuery());
  const sessions = createQuery(() => sessionsQuery());
  const client = useQueryClient();
  const id = $props.id();

  // The `/me` routes' audit actions, so a change in another tab or browser shows here.
  $effect(() => getLive()?.watch(ME_EVENTS));

  const sorted = $derived(sortCredentials(credentials.data ?? []));
  const sessionRows = $derived(sortSessions(sessions.data ?? []));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const dateTime = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  const day = (at: string | undefined) => (at ? date.format(Date.parse(at)) : "");
  const when = (at: string | undefined) => (at ? dateTime.format(Date.parse(at)) : m.never());
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // One line of what the last action did, or why it did not.
  let done = $state("");
  let failure = $state<{ title: string; error: unknown } | undefined>();
  function report(text: string) {
    failure = undefined;
    done = text;
  }
  function fail(title: string, error: unknown) {
    done = "";
    failure = { title, error };
  }
  const refreshCredentials = () => client.invalidateQueries({ queryKey: keys.myCredentials() });

  // Recovery codes, shown once after the first second step.
  let codes = $state<string[]>([]);
  const codesDialog = () => import("#lib/profile/CodesDialog.svelte");
  /** How often the dialog was asked for: each time it loads anew, so a failure does not stay in its place. */
  let codesAsked = $state(0);
  let codesOpen = $state(false);
  // Loaded before a second step is added: a dialog that fails to load once the codes exist would lose them for good.
  async function codesReady() {
    if (!RECOVERY_CODES_SERVED) return;
    codesAsked++;
    await loadPart(codesDialog);
  }
  function enrolled(answer: Enrolled, text: string) {
    report(text);
    // Codes this release cannot take are not shown: they would promise a way in that is not there.
    if (RECOVERY_CODES_SERVED && answer.recovery_codes.length) {
      codes = answer.recovery_codes;
      codesOpen = true;
    }
  }
  // Done (or Escape) takes the codes off the page and out of memory.
  $effect(() => {
    if (!codesOpen) codes = [];
  });

  // At another address than the console's own no passkey can be added: the page says where instead.
  const methods = createQuery(() => ({
    queryKey: keys.authMethods(),
    queryFn: async () => body(await api.GET("/api/v1/auth/methods")),
  }));
  const elsewhere = $derived(atOwnAddress(methods.data?.console_url, consolePath("/me")));

  // A passkey: the browser's prompt between `:begin` and `:finish`.
  const addPasskey = createMutation(() => ({
    ...SECRET,
    mutationFn: async () => {
      await codesReady();
      return enrolPasskey();
    },
    onMutate: () => report(""),
    onSuccess: (answer: Enrolled) => {
      enrolled(answer, m.passkeyAdded());
      addPasskey.reset();
    },
    onError: (error: unknown) =>
      fail(m.passkeyFailed({ reason: signInError(error, "passkey", undefined, undefined, true) }), error),
    onSettled: refreshCredentials,
  }));

  // An authenticator app: the key, then one code back (`TotpDialog.svelte`).
  const totpDialog = () => import("#lib/profile/TotpDialog.svelte");
  let totp = $state<Enrolment | undefined>();
  let totpOpen = $state(false);
  const beginTotp = createMutation(() => ({
    ...SECRET,
    mutationFn: async () => {
      await Promise.all([codesReady(), loadPart(totpDialog)]);
      return body(await api.POST("/api/v1/me/credentials/totp:begin"));
    },
    onMutate: () => report(""),
    onSuccess: (answer: Enrolment) => {
      totp = answer;
      totpOpen = true;
      beginTotp.reset();
    },
    onError: (error: unknown) => fail(m.totpFailed({ reason: reason(error) }), error),
  }));
  function totpEnrolled(answer: Enrolled) {
    totpOpen = false;
    enrolled(answer, m.totpAdded());
  }
  // Done, Cancel or Escape takes the key off the page and out of memory.
  $effect(() => {
    if (!totpOpen) totp = undefined;
  });

  // Remove a passkey or the app: asks once, naming it.
  type Removal = { credential: Credential; name: string };
  let removing = $state<Removal | undefined>();
  let removeOpen = $state(false);
  const remove = createMutation(() => ({
    mutationFn: async (r: Removal) => {
      await api.DELETE("/api/v1/me/credentials/{credential}", { params: { path: { credential: r.credential.id } } });
    },
    onMutate: () => report(""),
    onSuccess: (_: void, r: Removal) => {
      removeOpen = false;
      report(m.removed({ name: r.name }));
    },
    onError: (error: unknown, r: Removal) => {
      removeOpen = false;
      fail(isLastSecondStep(error) ? lastStep() : m.removeFailed({ name: r.name, reason: reason(error) }), error);
    },
    onSettled: refreshCredentials,
  }));
  function askRemove(credential: Credential, name: string) {
    removing = { credential, name };
    removeOpen = true;
  }
  const lastStep = () => (AUTHENTICATOR_APP_SERVED ? m.lastSecondStep() : m.lastPasskey());
  const passkeyName = (c: Credential) => c.name || m.unnamedPasskey();

  // The name and password forms are loaded when first opened (the page's size budget), and stay.
  const nameForm = () => import("#lib/profile/NameDialog.svelte");
  const passwordForm = () => import("#lib/profile/PasswordDialog.svelte");
  let naming = $state.raw<Naming | undefined>();
  let nameOpen = $state(false);
  function askName(asked: Naming) {
    naming = asked;
    nameOpen = true;
  }

  // Name a passkey, to tell the phone's from the laptop's.
  const askPasskeyName = (c: Credential) =>
    askName({
      title: m.renameTitle({ name: passkeyName(c) }),
      current: () => c.name ?? "",
      autocomplete: "off",
      save: async (name) => {
        report("");
        try {
          await api.POST("/api/v1/me/credentials/{credential}:rename", {
            params: { path: { credential: c.id } },
            body: { name },
          });
          report(m.passkeyRenamed({ name }));
        } finally {
          void refreshCredentials();
        }
      },
      refused: (error) => m.passkeyRenameFailed({ reason: reason(error) }),
    });

  // The theme: saved on the server (`PATCH /api/v1/me` with `If-Match`); the frame applies what `me` says.
  const theme = $derived(asTheme(me.data?.theme));
  // The radio's own value, put back to the server's when a save fails.
  let picked = $derived<Theme>(theme);
  const saveTheme = createMutation(() => ({
    mutationFn: async (next: Theme) => {
      // The radios are drawn from `me`, so it has been read; a save is never sent without its version.
      const read = me.data;
      if (!read) throw new Error(m.themeNotRead());
      return body(await api.PATCH("/api/v1/me", { params: { header: ifMatch(read.version) }, body: { theme: next } }));
    },
    onMutate: (next: Theme) => {
      report("");
      applyTheme(next);
    },
    onSuccess: (updated) => client.setQueryData(keys.me(), updated),
    onError: (error: unknown) => {
      applyTheme(theme);
      picked = theme;
      fail(m.themeSaveFailed({ reason: reason(error) }), error);
      void client.invalidateQueries({ queryKey: keys.me() });
    },
  }));
  function pickTheme(next: Theme) {
    if (me.data && next !== theme) saveTheme.mutate(next);
  }
  function themeLabel(t: Theme): string {
    if (t === "light") return frame.themeLight();
    if (t === "dark") return frame.themeDark();
    return frame.themeSystem();
  }

  // Name and time zone: a merge patch of one field on the version read (`If-Match`); the frame reads `me` too.
  async function patchMe(patch: MePatch): Promise<Me> {
    const read = me.data;
    if (!read) throw new Error(m.themeNotRead());
    return body(await api.PATCH("/api/v1/me", { params: { header: ifMatch(read.version) }, body: patch }));
  }
  const rereadMe = () => client.invalidateQueries({ queryKey: keys.me() });
  // Only a person has an address and changes their own name; a service principal's is the admin's.
  const isPerson = $derived(me.data?.email !== undefined);

  const openName = () =>
    askName({
      title: m.nameTitle(),
      current: () => me.data?.name ?? "",
      autocomplete: "name",
      save: async (name) => {
        report("");
        const updated = await patchMe({ name });
        client.setQueryData(keys.me(), updated);
        report(m.nameSaved({ name: updated.name }));
      },
      refused: (error) => {
        void rereadMe();
        // A 412: someone (another tab) changed the profile since it was read; the typed name stays for a second try.
        return error instanceof ApiError && error.status === 412
          ? m.nameStale()
          : m.nameSaveFailed({ reason: reason(error) });
      },
    });

  // The time zone: the server's IANA name, or none for this browser's; every date in the console follows it.
  const browserZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const zones = $derived.by(() => {
    const all = Intl.supportedValuesOf("timeZone");
    const saved = me.data?.time_zone;
    return saved && !all.includes(saved) ? [saved, ...all] : all;
  });
  // The select's own value, put back to the server's when a save fails.
  let zone = $derived(me.data?.time_zone ?? "");
  const saveZone = createMutation(() => ({
    mutationFn: (next: string) => patchMe({ time_zone: next === "" ? null : next }),
    onMutate: () => report(""),
    onSuccess: (updated: Me) => {
      client.setQueryData(keys.me(), updated);
      setTimeZone(updated.time_zone);
      report(updated.time_zone ? m.timeZoneSaved({ zone: updated.time_zone }) : m.timeZoneSavedBrowser());
    },
    onError: (error: unknown) => {
      zone = me.data?.time_zone ?? "";
      fail(m.timeZoneSaveFailed({ reason: reason(error) }), error);
      void rereadMe();
    },
  }));
  function pickZone() {
    if (me.data && zone !== (me.data.time_zone ?? "")) saveZone.mutate(zone);
  }

  let passwordAsked = $state(false);
  let passwordOpen = $state(false);
  function openPassword() {
    passwordAsked = true;
    passwordOpen = true;
  }
  function passwordChanged() {
    report(m.passwordChanged());
    // The change ends the other sessions and the CLI tokens.
    void client.invalidateQueries({ queryKey: keys.mySessions() });
    void client.invalidateQueries({ queryKey: keys.myTokens() });
    void refreshCredentials();
  }

  // Sessions: sign one out, or every one (this tab too, then the sign-in page from the server).
  const signOutOne = createMutation(() => ({
    mutationFn: async (s: Session) => {
      await api.DELETE("/api/v1/me/sessions/{session}", { params: { path: { session: s.id } } });
    },
    onMutate: () => report(""),
    onSuccess: (_: void, s: Session) => report(m.signedOut({ client: s.client, address: s.address })),
    onError: (error: unknown, s: Session) => fail(m.signOutFailed({ client: s.client, reason: reason(error) }), error),
    onSettled: () => client.invalidateQueries({ queryKey: keys.mySessions() }),
  }));
  let everywhereOpen = $state(false);
  const everywhere = createMutation(() => ({
    mutationFn: async () => {
      try {
        await api.POST("/api/v1/me/sessions:revoke-all");
      } catch (e) {
        // A `401`: this session had already ended, so there is nothing left to sign out.
        if (!(e instanceof ApiError && e.status === 401)) throw e;
      }
    },
    onMutate: () => report(""),
    onSuccess: () => {
      client.clear();
      location.assign(consolePath("/login"));
    },
    onError: (error: unknown) => {
      everywhereOpen = false;
      fail(m.everywhereFailed(), error);
    },
  }));
</script>

<svelte:head><title>{m.title()} · {frame.productName()}</title></svelte:head>
<div class="k-page p-page">
  <PageHead title={m.title()} />

  {#if done}
    <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
  {/if}
  {#if failure}<ErrorState error={failure.error} title={failure.title} />{/if}

  <div class="k-flow">
    <section class="k-card p-section" aria-labelledby="{id}-you">
      <h2 id="{id}-you">{m.identity()}</h2>
      {#if me.isPending}
        <Loading lines={2} />
      {:else if me.isError}
        <ErrorState read error={me.error} onRetry={() => me.refetch()} />
      {:else}
        <dl class="p-facts">
          <dt>{m.name()}</dt>
          <dd class="p-row">
            <span>{me.data.name}</span>
            {#if isPerson}
              <button class="k-btn k-btn--sm" onclick={openName}>{m.editName()}</button>
            {/if}
          </dd>
          {#if isPerson}
            <dt class="p-term">{m.email()}<HelpTip topic={m.email()} help={m.identityNote()} /></dt>
            <dd>{me.data.email}</dd>
          {/if}
        </dl>
        {#if !isPerson}<p class="sub">{m.identityNoteAdmin()}</p>{/if}
        {#if usageOf !== undefined}
          <p><a href={resolve("/(app)/w/[ws]/usage", { ws: usageOf })}>{m.myUsage()}</a></p>
        {/if}
      {/if}
    </section>

    <section class="k-card p-section" aria-labelledby="{id}-in">
      <h2 id="{id}-in">{m.signIn()}</h2>
      {#if credentials.isPending}
        <Loading lines={3} />
      {:else if credentials.isError}
        <ErrorState read error={credentials.error} onRetry={() => credentials.refetch()} />
      {:else}
        <dl class="p-facts">
          <dt>{m.password()}</dt>
          <dd class="p-row">
            {#if sorted.password}
              <span>{m.passwordSet({ date: day(sorted.password.created_at) })}</span>
              <button class="k-btn k-btn--sm" onclick={openPassword}>
                {m.changePassword()}
              </button>
            {:else}
              {m.passwordNone()}
            {/if}
          </dd>
          {#if AUTHENTICATOR_APP_SERVED}
            <dt>{m.secondStep()}</dt>
            <dd class="p-row">
              {#if sorted.totp}
                {@const app = sorted.totp}
                <span>{m.totpOn({ date: day(app.created_at) })}</span>
                <button
                  class="k-btn k-btn--sm"
                  aria-label={m.removeTotpName()}
                  disabled={remove.isPending}
                  onclick={() => askRemove(app, m.totpName())}
                >
                  {m.remove()}
                </button>
              {:else}
                <span>{m.totpOff()}</span>
                <button class="k-btn k-btn--sm" disabled={beginTotp.isPending} onclick={() => beginTotp.mutate()}>
                  {m.addTotp()}
                </button>
              {/if}
            </dd>
          {/if}
          {#if RECOVERY_CODES_SERVED}
            <dt>{m.recovery()}</dt>
            <dd>
              {sorted.recovery ? m.recoveryLeft({ count: sorted.recovery.remaining ?? 0 }) : m.recoveryNone()}
              {#if sorted.recovery}<p class="help">{m.recoveryHelp()}</p>{/if}
            </dd>
          {/if}
        </dl>
      {/if}
    </section>

    <section class="k-card p-section" aria-labelledby="{id}-pk">
      <div class="p-head">
        <div class="p-term">
          <h2 id="{id}-pk">{m.passkeys()}</h2>
          {#snippet help()}
            <p>{m.passkeysIntro()}</p>
            {#if !RECOVERY_CODES_SERVED}<p>{auth.recoverHow()}</p>{/if}
          {/snippet}
          <HelpTip topic={m.passkeys()} {help} />
        </div>
        {#if !elsewhere}
          <button
            class="k-btn"
            disabled={addPasskey.isPending || !credentials.isSuccess}
            onclick={() => addPasskey.mutate()}
          >
            <Icon name="lock" />{addPasskey.isPending ? m.adding() : m.addPasskey()}
          </button>
        {/if}
      </div>
      {#if elsewhere}<WrongAddress href={elsewhere} />{/if}
      {#if credentials.isSuccess}
        {#if sorted.passkeys.length === 0}
          <p>{m.passkeysEmpty()}</p>
        {:else}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.passkeysLabel()}>
            <table class="k-grid k-grid--rows">
              <thead>
                <tr>
                  <th>{m.colPasskey()}</th>
                  <th>{m.colAdded()}</th>
                  <th>{m.colLastUsed()}</th>
                  <th class="acts"><span class="sr-only">{m.colActions()}</span></th>
                </tr>
              </thead>
              <tbody>
                {#each sorted.passkeys as c (c.id)}
                  <tr>
                    <td class="lead">{passkeyName(c)}</td>
                    <td data-label={m.colAdded()}>{day(c.created_at)}</td>
                    <td data-label={m.colLastUsed()}>{when(c.last_used_at)}</td>
                    <td class="acts">
                      <MoreMenu name={passkeyName(c)}>
                        {#snippet items(close)}
                          <button
                            role="menuitem"
                            onclick={() => {
                              close();
                              askPasskeyName(c);
                            }}
                          >
                            {m.rename()}
                          </button>
                          <button
                            role="menuitem"
                            class="danger"
                            disabled={remove.isPending}
                            onclick={() => {
                              close();
                              askRemove(c, passkeyName(c));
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
        {/if}
      {/if}
    </section>

    <section class="k-card p-section" aria-labelledby="{id}-pref">
      <h2 id="{id}-pref">{m.preferences()}</h2>
      <fieldset class="p-themes" disabled={!me.data || saveTheme.isPending}>
        <legend class="k-label">{m.theme()}</legend>
        {#each THEMES as t (t)}
          <label class="k-check">
            <input type="radio" name="{id}-theme" value={t} bind:group={picked} onchange={() => pickTheme(t)} />
            {themeLabel(t)}
          </label>
        {/each}
      </fieldset>
      {#if isPerson}
        <div class="p-zone">
          <Field label={m.timeZone()} help={m.timeZoneHelp()}>
            {#snippet control(at)}
              <span class="k-select-wrap">
                <select
                  class="k-select"
                  {...at}
                  bind:value={zone}
                  onchange={pickZone}
                  disabled={!me.data || saveZone.isPending}
                >
                  <option value="">{m.timeZoneBrowser({ zone: browserZone })}</option>
                  {#each zones as z (z)}<option value={z}>{z}</option>{/each}
                </select>
                <Icon name="cd" small />
              </span>
            {/snippet}
          </Field>
        </div>
      {/if}
    </section>

    <section class="k-card p-section k-flow-wide" aria-labelledby="{id}-ses">
      <div class="p-head">
        <h2 id="{id}-ses">{m.sessions()}</h2>
        <button class="k-btn k-btn--danger" disabled={everywhere.isPending} onclick={() => (everywhereOpen = true)}>
          {m.signOutEverywhere()}
        </button>
      </div>
      {#if sessions.isPending}
        <Loading lines={3} />
      {:else if sessions.isError}
        <ErrorState read error={sessions.error} onRetry={() => sessions.refetch()} />
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.sessionsLabel()}>
          <table class="k-grid k-grid--rows">
            <thead>
              <tr>
                <th>{m.colClient()}</th>
                <th>{m.colAddress()}</th>
                <th class="p-opened wide">{m.colOpened()}</th>
                <th>{m.colLastSeen()}</th>
                <th class="acts"><span class="sr-only">{m.colActions()}</span></th>
              </tr>
            </thead>
            <tbody>
              {#each sessionRows as s (s.id)}
                <tr>
                  <td class="lead">
                    {s.client}
                    {#if s.current}<span class="k-badge k-badge--ok">{m.thisBrowser()}</span>{/if}
                  </td>
                  <td class="mono">{s.address}</td>
                  <td class="p-opened wide">{when(s.created_at)}</td>
                  <td data-label={m.colLastSeen()}>{when(s.last_seen_at)}</td>
                  <td class="acts">
                    {#if !s.current}
                      <MoreMenu name={m.sessionName({ client: s.client, address: s.address })}>
                        {#snippet items(close)}
                          <button
                            role="menuitem"
                            disabled={signOutOne.isPending}
                            onclick={() => {
                              close();
                              signOutOne.mutate(s);
                            }}
                          >
                            {m.signOut()}
                          </button>
                        {/snippet}
                      </MoreMenu>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  </div>
</div>

{#if removing}
  {@const r = removing}
  <Confirm
    bind:open={removeOpen}
    title={m.removeTitle({ name: r.name })}
    action={m.remove()}
    danger
    busy={remove.isPending}
    onconfirm={() => remove.mutate(r)}
  >
    <p>{m.removeBody()}</p>
  </Confirm>
{/if}

{#if naming}
  {@const asked = naming}
  <Lazy load={nameForm}>
    {#snippet children(NameDialog)}<NameDialog bind:open={nameOpen} naming={asked} />{/snippet}
  </Lazy>
{/if}

{#if passwordAsked}
  <Lazy load={passwordForm}>
    {#snippet children(PasswordDialog)}
      <PasswordDialog bind:open={passwordOpen} onsend={() => report("")} onchanged={passwordChanged} />
    {/snippet}
  </Lazy>
{/if}

<Confirm
  bind:open={everywhereOpen}
  title={m.everywhereTitle()}
  action={m.signOutEverywhere()}
  danger
  busy={everywhere.isPending}
  onconfirm={() => everywhere.mutate()}
>
  <p>{m.everywhereBody()}</p>
</Confirm>

{#if totp}
  {@const enrolment = totp}
  <Lazy load={totpDialog}>
    {#snippet children(TotpDialog)}
      <TotpDialog bind:open={totpOpen} {enrolment} onenrolled={totpEnrolled} onsettled={refreshCredentials} />
    {/snippet}
  </Lazy>
{/if}

{#if codesAsked}
  {#key codesAsked}
    <Lazy load={codesDialog}>
      {#snippet children(CodesDialog)}<CodesDialog bind:open={codesOpen} {codes} />{/snippet}
    </Lazy>
  {/key}
{/if}
