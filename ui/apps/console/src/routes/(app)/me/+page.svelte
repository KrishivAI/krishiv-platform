<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- My profile, `/me`: one column of the person's name and email, sign-in
     (password, authenticator app, recovery codes), passkeys (add, remove), the theme, and where they are signed in
     (sign out one, or everywhere). Removing the last second step the organization needs is the server's `409
     last_second_step`, said as such. A person changes their own name, time zone and password; the address is the
     admin's (`PATCH /api/v1/me`, `password:change`). -->
<script lang="ts">
  import "#lib/profile/profile.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import { enrolPasskey, otpauthUri } from "#lib/auth/ceremony.ts";
  import { signInError } from "#lib/auth/errors.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/profile.ts";
  import { locale, setTimeZone, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { MIN_PASSWORD, tooShort } from "#lib/auth/password.ts";
  import { consolePath } from "#lib/nav.ts";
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
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { applyTheme, asTheme, type Theme, THEMES } from "#lib/theme.ts";
  import Icon from "#lib/ui/Icon.svelte";

  type Enrolled = components["schemas"]["Enrolled"];
  type Enrolment = components["schemas"]["TotpEnrolment"];
  type Me = components["schemas"]["Me"];
  type MePatch = components["schemas"]["MePatch"];

  const me = createQuery(meQuery);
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
  let codesOpen = $state(false);
  let copied = $state(false);
  function enrolled(answer: Enrolled, text: string) {
    report(text);
    if (answer.recovery_codes.length) {
      codes = answer.recovery_codes;
      copied = false;
      codesOpen = true;
    }
  }
  // Done (or Escape) takes the codes off the page and out of memory.
  $effect(() => {
    if (!codesOpen) {
      codes = [];
      copied = false;
    }
  });
  async function copyCodes() {
    try {
      await navigator.clipboard.writeText(codes.join("\n"));
      copied = true;
    } catch {
      // No clipboard: the codes are on the page to select by hand.
    }
  }

  // A passkey: the browser's prompt between `:begin` and `:finish`.
  const addPasskey = createMutation(() => ({
    ...SECRET,
    mutationFn: enrolPasskey,
    onMutate: () => report(""),
    onSuccess: (answer: Enrolled) => {
      enrolled(answer, m.passkeyAdded());
      addPasskey.reset();
    },
    onError: (error: unknown) => fail(m.passkeyFailed({ reason: signInError(error, "passkey") }), error),
    onSettled: refreshCredentials,
  }));

  // An authenticator app: the key, then one code back.
  let totp = $state<Enrolment | undefined>();
  let totpOpen = $state(false);
  let code = $state("");
  const appUri = $derived.by(() => {
    try {
      return totp ? otpauthUri(totp.uri) : undefined;
    } catch {
      return undefined;
    }
  });
  const beginTotp = createMutation(() => ({
    ...SECRET,
    mutationFn: async () => body(await api.POST("/api/v1/me/credentials/totp:begin")),
    onMutate: () => report(""),
    onSuccess: (answer: Enrolment) => {
      totp = answer;
      code = "";
      totpOpen = true;
      beginTotp.reset();
    },
    onError: (error: unknown) => fail(m.totpFailed({ reason: reason(error) }), error),
  }));
  const finishTotp = createMutation(() => ({
    ...SECRET,
    mutationFn: async (sent: { challenge_id: string; code: string }) =>
      body(await api.POST("/api/v1/me/credentials/totp:finish", { body: sent })),
    onSuccess: (answer: Enrolled) => {
      totpOpen = false;
      totp = undefined;
      enrolled(answer, m.totpAdded());
      finishTotp.reset();
    },
    onSettled: refreshCredentials,
  }));
  // Cancel (or Escape) takes the key off the page and out of memory.
  $effect(() => {
    if (!totpOpen) {
      totp = undefined;
      code = "";
      untrack(() => finishTotp.reset());
    }
  });
  function confirmTotp() {
    if (!totp || code.trim() === "") return;
    finishTotp.mutate({ challenge_id: totp.challenge_id, code: code.trim() });
  }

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
      fail(
        isLastSecondStep(error) ? m.lastSecondStep() : m.removeFailed({ name: r.name, reason: reason(error) }),
        error,
      );
    },
    onSettled: refreshCredentials,
  }));
  function askRemove(credential: Credential, name: string) {
    removing = { credential, name };
    removeOpen = true;
  }
  const passkeyName = (c: Credential) => c.name || m.unnamedPasskey();

  // Name a passkey, to tell the phone's from the laptop's.
  let naming = $state<Credential | undefined>();
  let passkeyNameOpen = $state(false);
  let newPasskeyName = $state("");
  let passkeyNameError = $state("");
  const renamePasskey = createMutation(() => ({
    mutationFn: async (r: { credential: Credential; name: string }) => {
      await api.POST("/api/v1/me/credentials/{credential}:rename", {
        params: { path: { credential: r.credential.id } },
        body: { name: r.name },
      });
    },
    onMutate: () => report(""),
    onSuccess: (_: void, r: { credential: Credential; name: string }) => {
      passkeyNameOpen = false;
      report(m.passkeyRenamed({ name: r.name }));
    },
    onError: (error: unknown) => {
      passkeyNameError = m.passkeyRenameFailed({ reason: reason(error) });
    },
    onSettled: refreshCredentials,
  }));
  function askPasskeyName(credential: Credential) {
    naming = credential;
    newPasskeyName = credential.name ?? "";
    passkeyNameError = "";
    renamePasskey.reset();
    passkeyNameOpen = true;
  }
  function confirmPasskeyName() {
    const name = newPasskeyName.trim();
    if (!naming) return;
    if (!nameFits(name)) passkeyNameError = m.nameRule();
    else if (name === naming.name) passkeyNameOpen = false;
    else renamePasskey.mutate({ credential: naming, name });
  }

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

  /** The server's rule for a trimmed name. */
  const nameFits = (name: string) => name !== "" && [...name].length <= 255;
  let nameOpen = $state(false);
  let newName = $state("");
  let nameError = $state("");
  function openName() {
    if (!me.data) return;
    newName = me.data.name;
    nameError = "";
    rename.reset();
    nameOpen = true;
  }
  const rename = createMutation(() => ({
    mutationFn: (name: string) => patchMe({ name }),
    onMutate: () => report(""),
    onSuccess: (updated: Me) => {
      client.setQueryData(keys.me(), updated);
      nameOpen = false;
      report(m.nameSaved({ name: updated.name }));
    },
    onError: (error: unknown) => {
      // A 412: someone (another tab) changed the profile since it was read; the typed name stays for a second try.
      nameError =
        error instanceof ApiError && error.status === 412 ? m.nameStale() : m.nameSaveFailed({ reason: reason(error) });
      void rereadMe();
    },
  }));
  function confirmName() {
    const name = newName.trim();
    if (!nameFits(name)) {
      nameError = m.nameRule();
      return;
    }
    if (name === me.data?.name) nameOpen = false;
    else rename.mutate(name);
  }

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

  // The password: the current one and the new one twice; the server ends the other sessions and CLI tokens.
  let passwordOpen = $state(false);
  let current = $state("");
  let next = $state("");
  let repeat = $state("");
  let passwordError = $state("");
  function openPassword() {
    passwordError = "";
    passwordOpen = true;
  }
  // Closing the dialog, by a change or Cancel, empties the three fields; the mutation keeps no password either.
  $effect(() => {
    if (!passwordOpen) {
      current = next = repeat = "";
      untrack(() => changePassword.reset());
    }
  });
  const changePassword = createMutation(() => ({
    ...SECRET,
    mutationFn: async (change: { current: string; new: string }) => {
      await api.POST("/api/v1/me/credentials/password:change", { body: change });
    },
    onMutate: () => report(""),
    onSuccess: () => {
      passwordOpen = false;
      report(m.passwordChanged());
      changePassword.reset();
      // The change ends the other sessions and the CLI tokens.
      void client.invalidateQueries({ queryKey: keys.mySessions() });
      void client.invalidateQueries({ queryKey: keys.myTokens() });
      void refreshCredentials();
    },
    onError: (error: unknown) => {
      passwordError = passwordRefusal(error);
      changePassword.reset();
    },
  }));
  function passwordRefusal(error: unknown): string {
    if (error instanceof ApiError && [error.errorClass, error.code].some((c) => /^(krishiv_)?wrong_password$/i.test(c)))
      return m.passwordWrong();
    if (
      error instanceof ApiError &&
      [error.errorClass, error.code].some((c) => /^(krishiv_)?password_sign_in_off$/i.test(c))
    )
      return m.passwordOff();
    return m.passwordFailed({ reason: reason(error) });
  }
  function confirmPassword() {
    if (tooShort(next)) passwordError = m.passwordShort({ count: MIN_PASSWORD });
    else if (next !== repeat) passwordError = m.passwordMismatch();
    else changePassword.mutate({ current, new: next });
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
  <div class="k-page-head"><h1>{m.title()}</h1></div>

  {#if done}
    <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
  {/if}
  {#if failure}<ErrorState error={failure.error} title={failure.title} />{/if}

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
            <button class="k-btn k-btn--sm" disabled={rename.isPending} onclick={openName}>{m.editName()}</button>
          {/if}
        </dd>
        {#if isPerson}
          <dt>{m.email()}</dt>
          <dd>{me.data.email}</dd>
        {/if}
      </dl>
      <p class="sub">{isPerson ? m.identityNote() : m.identityNoteAdmin()}</p>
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
            <button class="k-btn k-btn--sm" disabled={changePassword.isPending} onclick={openPassword}>
              {m.changePassword()}
            </button>
          {:else}
            {m.passwordNone()}
          {/if}
        </dd>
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
        <dt>{m.recovery()}</dt>
        <dd>
          {sorted.recovery ? m.recoveryLeft({ count: sorted.recovery.remaining ?? 0 }) : m.recoveryNone()}
          {#if sorted.recovery}<p class="help">{m.recoveryHelp()}</p>{/if}
        </dd>
      </dl>
    {/if}
  </section>

  <section class="k-card p-section" aria-labelledby="{id}-pk">
    <div class="p-head">
      <h2 id="{id}-pk">{m.passkeys()}</h2>
      <button
        class="k-btn"
        disabled={addPasskey.isPending || !credentials.isSuccess}
        onclick={() => addPasskey.mutate()}
      >
        <Icon name="lock" />{addPasskey.isPending ? m.adding() : m.addPasskey()}
      </button>
    </div>
    <p class="sub">{m.passkeysIntro()}</p>
    {#if credentials.isSuccess}
      {#if sorted.passkeys.length === 0}
        <p>{m.passkeysEmpty()}</p>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.passkeysLabel()}>
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th>{m.colPasskey()}</th>
                <th>{m.colAdded()}</th>
                <th>{m.colLastUsed()}</th>
                <th><span class="sr-only">{m.colActions()}</span></th>
              </tr>
            </thead>
            <tbody>
              {#each sorted.passkeys as c (c.id)}
                <tr>
                  <td class="lead" data-label={m.colPasskey()}>{passkeyName(c)}</td>
                  <td data-label={m.colAdded()}>{day(c.created_at)}</td>
                  <td data-label={m.colLastUsed()}>{when(c.last_used_at)}</td>
                  <td data-label={m.colActions()}>
                    <button
                      class="k-btn k-btn--sm"
                      aria-label={m.renameName({ name: passkeyName(c) })}
                      disabled={renamePasskey.isPending}
                      onclick={() => askPasskeyName(c)}
                    >
                      {m.rename()}
                    </button>
                    <button
                      class="k-btn k-btn--sm"
                      aria-label={m.removeName({ name: passkeyName(c) })}
                      disabled={remove.isPending}
                      onclick={() => askRemove(c, passkeyName(c))}
                    >
                      {m.remove()}
                    </button>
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
      <div class="k-field p-zone">
        <label for="{id}-zone">{m.timeZone()}</label>
        <select
          id="{id}-zone"
          class="k-input"
          bind:value={zone}
          onchange={pickZone}
          disabled={!me.data || saveZone.isPending}
          aria-describedby="{id}-zone-h"
        >
          <option value="">{m.timeZoneBrowser({ zone: browserZone })}</option>
          {#each zones as z (z)}<option value={z}>{z}</option>{/each}
        </select>
        <p class="help" id="{id}-zone-h">{m.timeZoneHelp()}</p>
      </div>
    {/if}
  </section>

  <section class="k-card p-section" aria-labelledby="{id}-ses">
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
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th>{m.colClient()}</th>
              <th>{m.colAddress()}</th>
              <th class="p-opened">{m.colOpened()}</th>
              <th>{m.colLastSeen()}</th>
              <th><span class="sr-only">{m.colActions()}</span></th>
            </tr>
          </thead>
          <tbody>
            {#each sessionRows as s (s.id)}
              <tr>
                <td class="lead" data-label={m.colClient()}>
                  {s.client}
                  {#if s.current}<span class="k-badge k-badge--ok">{m.thisBrowser()}</span>{/if}
                </td>
                <td class="mono" data-label={m.colAddress()}>{s.address}</td>
                <td class="p-opened" data-label={m.colOpened()}>{when(s.created_at)}</td>
                <td data-label={m.colLastSeen()}>{when(s.last_seen_at)}</td>
                <td class:p-none={s.current} data-label={s.current ? undefined : m.colActions()}>
                  {#if !s.current}
                    <button
                      class="k-btn k-btn--sm"
                      aria-label={m.signOutName({ client: s.client, address: s.address })}
                      disabled={signOutOne.isPending}
                      onclick={() => signOutOne.mutate(s)}
                    >
                      {m.signOut()}
                    </button>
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

<Confirm
  bind:open={nameOpen}
  title={m.nameTitle()}
  action={m.save()}
  busy={rename.isPending || newName.trim() === ""}
  onconfirm={confirmName}
>
  <div class="k-field" class:k-field--error={nameError}>
    <label for="{id}-name">{m.nameLabel()}</label>
    <input
      id="{id}-name"
      class="k-input"
      bind:value={newName}
      autocomplete="name"
      aria-invalid={nameError ? "true" : undefined}
      aria-describedby={nameError ? `${id}-name-e` : undefined}
    />
    {#if nameError}<p class="k-field-msg" id="{id}-name-e" role="alert">{nameError}</p>{/if}
  </div>
</Confirm>

<Confirm
  bind:open={passkeyNameOpen}
  title={m.renameTitle({ name: naming ? passkeyName(naming) : "" })}
  action={m.save()}
  busy={renamePasskey.isPending || newPasskeyName.trim() === ""}
  onconfirm={confirmPasskeyName}
>
  <div class="k-field" class:k-field--error={passkeyNameError}>
    <label for="{id}-pkname">{m.nameLabel()}</label>
    <input
      id="{id}-pkname"
      class="k-input"
      bind:value={newPasskeyName}
      autocomplete="off"
      aria-invalid={passkeyNameError ? "true" : undefined}
      aria-describedby={passkeyNameError ? `${id}-pkname-e` : undefined}
    />
    {#if passkeyNameError}<p class="k-field-msg" id="{id}-pkname-e" role="alert">{passkeyNameError}</p>{/if}
  </div>
</Confirm>

<Confirm
  bind:open={passwordOpen}
  title={m.passwordTitle()}
  action={m.changePassword()}
  busy={changePassword.isPending || current === "" || next === ""}
  onconfirm={confirmPassword}
>
  <p>{m.passwordBody()}</p>
  <div class="k-field">
    <label for="{id}-pw-now">{m.passwordCurrent()}</label>
    <input id="{id}-pw-now" class="k-input" type="password" bind:value={current} autocomplete="current-password" />
  </div>
  <div class="k-field" class:k-field--error={passwordError}>
    <label for="{id}-pw-new">{m.passwordNew()}</label>
    <input
      id="{id}-pw-new"
      class="k-input"
      type="password"
      bind:value={next}
      autocomplete="new-password"
      aria-describedby="{id}-pw-h"
    />
    <p class="help" id="{id}-pw-h">{m.passwordShort({ count: MIN_PASSWORD })}</p>
  </div>
  <div class="k-field" class:k-field--error={passwordError}>
    <label for="{id}-pw-again">{m.passwordRepeat()}</label>
    <input id="{id}-pw-again" class="k-input" type="password" bind:value={repeat} autocomplete="new-password" />
  </div>
  {#if passwordError}<p class="k-field-msg" role="alert">{passwordError}</p>{/if}
</Confirm>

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
  {@const t = totp}
  <Confirm
    bind:open={totpOpen}
    title={m.totpTitle()}
    action={m.confirm()}
    busy={finishTotp.isPending || code.trim() === ""}
    onconfirm={confirmTotp}
  >
    <p>{m.totpBody()}</p>
    <div class="k-field">
      <span class="k-label">{m.totpKey()}</span>
      <code class="k-code p-secret">{t.secret}</code>
    </div>
    {#if appUri}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an otpauth: address opens the person's app -->
      <a class="k-btn" href={appUri}>{m.totpOpen()}</a>
    {/if}
    <div class="k-field">
      <label for="{id}-code">{m.codeLabel()}</label>
      <input id="{id}-code" class="k-input" bind:value={code} inputmode="numeric" autocomplete="one-time-code" />
    </div>
    {#if finishTotp.isError}<p class="k-field-msg" role="alert">{signInError(finishTotp.error, "code")}</p>{/if}
  </Confirm>
{/if}

<Confirm bind:open={codesOpen} title={m.codesTitle()} action={m.codesDone()} onconfirm={() => (codesOpen = false)}>
  <p>{m.codesBody()}</p>
  <ul class="p-codes mono" aria-label={m.codesTitle()}>
    {#each codes as c (c)}<li>{c}</li>{/each}
  </ul>
  <button class="k-btn" type="button" onclick={copyCodes}>
    <Icon name={copied ? "check" : "copy"} />{copied ? m.codesCopied() : m.codesCopy()}
  </button>
</Confirm>
