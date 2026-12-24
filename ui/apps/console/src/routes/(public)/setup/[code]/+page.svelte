<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- First start, `/setup/{code}` (setup.html): the one-use link `krishiv admin init`
     prints. GET /api/v1/auth/setup/{code} says how long the link lasts (shown as a
     local time, never the host or the build);
     one form, one call (`POST /api/v1/auth/setup`: code, organization, name, email, password) makes the
     organization and you its first person. A `400` names the refused field in `details` (setup.rs: the organization's
     name a setup link needs, a name or address out of shape, the password): its sentence goes under that field, which
     takes focus; only a refusal that names none of the form's fields shows the sentence under the form. The form is
     `novalidate`: an empty field gets the console's sentence under it (every one, not the browser's first only). The session it opens is restricted, so the second step chosen on the form is enrolled
     next, then the console. A used or expired link cannot tell which happened, so it offers both: sign in if you
     already set up with it, or run the command for a new link. A link that ends while its form is open keeps the form
     and what was typed: the ended-link sentence goes above it and the button is disabled (also when a refetch, on
     focus, finds the link gone). Only a send the server answers `404` (the link used meanwhile) turns to the
     used-link page, whatever the refetch after it answers. A refusal names the field only while it still holds the value that was sent.
     A recovery link (`kind: recover`, from `krishiv admin init --recover`, identity setup.rs) opens the same form
     without the organization field (the server refuses one there) and adds one more organization admin: on a
     one-person install it is the way back in after a lost passkey. While this release serves no one-time codes
     (`served.ts`), the second step is a passkey, set up on the next page; a browser that cannot add one is told so
     before the link is used. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import { tooLong, tooShort } from "#lib/auth/password.ts";
  import Enrol from "#lib/auth/Enrol.svelte";
  import FormError from "#lib/auth/FormError.svelte";
  import { stageOf, type Stage } from "#lib/auth/flow.ts";
  import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "#lib/auth/served.ts";
  import { passkeysAvailable } from "#lib/auth/webauthn.ts";
  import * as auth from "#lib/i18n/gen/auth.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/setup.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { sessionEndedHref } from "#lib/nav.ts";
  import { forgetSetupRedirects } from "#lib/prefs.ts";
  import Icon from "#lib/ui/Icon.svelte";

  const SOON_MS = 5 * 60_000;
  const code = $derived(page.params.code ?? "");
  const queryClient = useQueryClient();
  const link = createQuery(() => ({
    queryKey: keys.setupLink(code),
    queryFn: async () => body(await api.GET("/api/v1/auth/setup/{code}", { params: { path: { code } } })),
  }));
  const gone = $derived(link.error instanceof ApiError && [404, 410].includes(link.error.status));
  // A recovery link: no organization field, its own words. Known once the link was read (a gone link keeps the
  // kind read before it went).
  const recover = $derived(link.data?.kind === "recover");
  const usable = $derived(link.data?.kind === "setup" || recover);
  // Without the authenticator app the second step is a passkey: a browser that cannot add one stops here, for a setup
  // link and a recovery link alike, and the link stays unused.
  const noPasskey = !AUTHENTICATOR_APP_SERVED && !passkeysAvailable();
  // A clock the page reads, so an open page turns to "soon", and then to the ended link, as time passes.
  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 15_000);
    return () => clearInterval(tick);
  });
  const msLeft = $derived.by(() => {
    const at = link.data?.expires_at;
    return at ? Math.max(0, Date.parse(at) - now) : undefined;
  });
  // The form was shown with time left: when the link then ends, the form stays (with what was typed), disabled.
  let opened = $state(false);
  $effect(() => {
    if (msLeft !== undefined && msLeft > 0) opened = true;
  });
  const ended = $derived(msLeft === 0);
  // The send itself found the link used (another tab, a second admin): the used-link page, not the kept form.
  let usedOnSend = $state(false);
  // The open form can no longer be sent: the link ended, or a refetch found it gone.
  const closed = $derived(ended || gone);
  // The expiry is a time of day in the person's zone, not a countdown; under 5 minutes (unrounded) it is "soon".
  const expiry = $derived.by(() => {
    const at = link.data?.expires_at;
    if (!at || msLeft === undefined || msLeft === 0) return undefined;
    if (msLeft < SOON_MS) return recover ? m.recoverExpiresSoon() : m.expiresSoon();
    const when = new Date(at);
    const day = (d: Date) => new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "short" }).format(d);
    const style: Intl.DateTimeFormatOptions =
      day(when) === day(new Date(now)) ? { timeStyle: "short" } : { dateStyle: "medium", timeStyle: "short" };
    const time = new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), ...style }).format(when);
    return recover ? m.recoverExpiresAt({ time }) : m.expiresAt({ time });
  });

  let organization = $state("");
  let name = $state("");
  let email = $state("");
  let password = $state("");
  let second: "passkey" | "totp" = $state(passkeysAvailable() || !AUTHENTICATOR_APP_SERVED ? "passkey" : "totp");
  let tried = $state(false);
  let busy = $state(false);
  let error: unknown = $state(undefined);
  let stage: Stage | undefined = $state();

  type Field = "organization" | "name" | "email" | "password";
  const FIELDS: readonly Field[] = ["organization", "name", "email", "password"];
  const REFUSED: Record<Field, () => string> = {
    organization: m.refusedOrganization,
    name: m.refusedName,
    email: m.refusedEmail,
    password: m.refusedPassword,
  };
  // The form's field a `400 invalid_request` names, if any (the first in the form's order).
  const refused = $derived.by((): Field | undefined => {
    if (!(error instanceof ApiError) || error.status !== 400) return undefined;
    const details = error.body?.details;
    if (!Array.isArray(details)) return undefined;
    return FIELDS.find((f) => details.some((d) => d.field === f));
  });
  // What the last call sent: a refusal holds only while its field still has that value.
  let sent: Record<Field, string> | undefined = $state();
  const current = (f: Field): string => ({ organization, name, email, password })[f];
  const MAX_CHARS = 255;
  // Before any call, once the person tried to send: an empty field, or a password too short (the console's own
  // sentences, `novalidate`, so every empty field is named and not only the browser's first).
  function local(f: Field): string | undefined {
    if (!tried) return undefined;
    switch (f) {
      case "organization":
        return !recover && organization.trim() === "" ? m.refusedOrganization() : undefined;
      case "name":
        return name.trim() === "" ? m.refusedName() : undefined;
      case "email":
        return email.trim() === "" ? m.missingEmail() : undefined;
      default:
        if (tooShort(password)) return auth.passwordShort();
        return tooLong(password) ? auth.passwordLong() : undefined;
    }
  }
  // The server's refusal of a field: a name too long names the limit, an empty one only asks for it.
  function server(f: Field): string | undefined {
    if (refused !== f || sent === undefined || current(f) !== sent[f]) return undefined;
    if (f === "organization" && organization.trim().length > MAX_CHARS) return m.longOrganization();
    if (f === "name" && name.trim().length > MAX_CHARS) return m.longName();
    return REFUSED[f]();
  }
  const msgs = $derived(
    Object.fromEntries(FIELDS.map((f) => [f, local(f) ?? server(f)])) as Record<Field, string | undefined>,
  );

  // The refused field takes focus once the answer is drawn.
  $effect(() => {
    if (refused !== undefined && !busy) document.getElementById(refused)?.focus();
  });

  function submit(event: SubmitEvent) {
    event.preventDefault();
    tried = true;
    if (noPasskey) return;
    const first = FIELDS.find((f) => local(f) !== undefined);
    if (first !== undefined) {
      document.getElementById(first)?.focus();
      return;
    }
    busy = true;
    error = undefined;
    sent = { organization, name, email, password };
    void (async () => {
      try {
        const done = body(
          await api.POST("/api/v1/auth/setup", {
            body: {
              code,
              ...(recover ? {} : { organization: organization.trim() }),
              name: name.trim(),
              email: email.trim(),
              password,
            },
          }),
        );
        password = "";
        sent = undefined;
        stage = stageOf(done);
        if (stage.kind === "signed_in") home();
      } catch (e) {
        error = e;
        // A link used meanwhile (another tab, a second admin): show the used-link state.
        if (e instanceof ApiError && [404, 410].includes(e.status)) {
          usedOnSend = true;
          // The form is gone for good: do not keep the password in page state.
          password = "";
          sent = undefined;
          void link.refetch();
        }
      } finally {
        busy = false;
      }
    })();
  }

  const title = $derived(recover ? m.recoverTitle() : m.title());

  function home() {
    forgetSetupRedirects(); // a reinstall at the same address: the browser may remember the old install's first run
    queryClient.clear();
    void goto(resolve("/"), { replaceState: true }); // `/` opens the new workspace
  }

  // The restricted session ended before a second step was added: sign in again, which lands in the same stage.
  function signInAgain() {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- sessionEndedHref resolves the login path
    void goto(sessionEndedHref("/"), { replaceState: true });
  }
</script>

<svelte:head><title>{title} · {frame.productName()}</title></svelte:head>
<AuthCard>
  {#if stage?.kind === "enrol"}
    <Enrol kind={second} steps onDone={home} onSessionEnded={signInAgain} />
  {:else if stage !== undefined && stage.kind !== "signed_in"}
    <h1>{title}</h1>
    <p role="alert">{auth.unknownStep()}</p>
  {:else if link.isPending}
    <h1>{title}</h1>
    <Loading stage={m.loading()} />
  {:else if usedOnSend || (gone && !opened) || (ended && !opened && !link.isError)}
    <h1>{title}</h1>
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <div>
        <strong>{m.expiredTitle()}</strong>
        <p>{recover ? m.recoverExpiredBody() : m.expiredBody()}</p>
      </div>
    </div>
    <a class="k-btn k-btn--primary" href={resolve("/(public)/login")}>{m.signIn()}</a>
  {:else if link.isError && !(gone && opened)}
    <h1>{title}</h1>
    <ErrorState plain error={link.error} onRetry={() => link.refetch()} />
  {:else if !usable}
    <h1>{title}</h1>
    <p role="alert">{m.otherKind()}</p>
  {:else}
    <div>
      <p class="auth-step">{RECOVERY_CODES_SERVED ? auth.stepAccount() : auth.stepAccountOfTwo()}</p>
      <h1>{title}</h1>
      {#if recover}<p class="muted">{m.recoverBody()}</p>{/if}
      {#if expiry}<p class="muted">{expiry}</p>{/if}
    </div>
    {#if noPasskey}<p class="k-callout k-callout--warn" role="alert">{auth.passkeyRequired()}</p>{/if}
    {#if closed}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <div>
          <strong>{m.expiredTitle()}</strong>
          <p>{recover ? m.recoverExpiredBody() : m.expiredBody()}</p>
        </div>
      </div>
    {/if}
    <form class="stack" novalidate onsubmit={submit}>
      {#if !recover}<div class={["k-field", msgs.organization !== undefined && "k-field--error"]}>
          <label for="organization">{m.organization()}</label>
          <input
            id="organization"
            class="k-input"
            autocomplete="organization"
            bind:value={organization}
            aria-describedby="organization-help"
            aria-invalid={msgs.organization !== undefined}
            required
          />
          {#if msgs.organization !== undefined}
            <p class="k-field-msg" id="organization-help"><Icon name="err" small />{msgs.organization}</p>
          {:else}
            <p class="help" id="organization-help">{m.organizationHelp()}</p>
          {/if}
        </div>{/if}
      <div class={["k-field", msgs.name !== undefined && "k-field--error"]}>
        <label for="name">{m.name()}</label>
        <input
          id="name"
          class="k-input"
          autocomplete="name"
          bind:value={name}
          aria-describedby={msgs.name !== undefined ? "name-msg" : undefined}
          aria-invalid={msgs.name !== undefined}
          required
        />
        {#if msgs.name !== undefined}<p class="k-field-msg" id="name-msg"><Icon name="err" small />{msgs.name}</p>{/if}
      </div>
      <div class={["k-field", msgs.email !== undefined && "k-field--error"]}>
        <label for="email">{auth.email()}</label>
        <input
          id="email"
          class="k-input"
          type="email"
          autocomplete="username"
          bind:value={email}
          aria-describedby={msgs.email !== undefined ? "email-msg" : undefined}
          aria-invalid={msgs.email !== undefined}
          required
        />
        {#if msgs.email !== undefined}
          <p class="k-field-msg" id="email-msg"><Icon name="err" small />{msgs.email}</p>
        {/if}
      </div>
      <div class={["k-field", msgs.password !== undefined && "k-field--error"]}>
        <label for="password">{auth.password()}</label>
        <input
          id="password"
          class="k-input"
          type="password"
          autocomplete="new-password"
          bind:value={password}
          aria-describedby="password-help"
          aria-invalid={msgs.password !== undefined}
          required
        />
        {#if msgs.password !== undefined}
          <p class="k-field-msg" id="password-help"><Icon name="err" small />{msgs.password}</p>
        {:else}
          <p class="help" id="password-help">{auth.passwordHelp()}</p>
        {/if}
      </div>
      {#if passkeysAvailable() && AUTHENTICATOR_APP_SERVED}
        <fieldset class="auth-choice auth-choice--framed">
          <legend class="k-label">{auth.enrolLegend()}</legend>
          <label class="k-check">
            <input type="radio" name="second-step" bind:group={second} value="passkey" />{auth.enrolPasskey()}
          </label>
          <label class="k-check">
            <input type="radio" name="second-step" bind:group={second} value="totp" />{auth.enrolTotp()}
          </label>
          <p class="help">{auth.enrolCodesNote()}</p>
        </fieldset>
      {/if}
      <button class="k-btn k-btn--primary" disabled={busy || closed || noPasskey}>{m.submit()}</button>
    </form>
    {#if error instanceof ApiError && error.status === 409 && !closed}
      <!-- A 409 is an address someone has, or a link that no longer fits the install; the server says which only in
           English, so one sentence names both and what to do. -->
      <p class="k-callout k-callout--warn" role="alert">{recover ? m.recoverConflict() : m.conflict()}</p>
    {:else if error !== undefined && refused === undefined && !closed}
      <FormError {error} invalid={recover ? m.recoverInvalid() : m.invalid()} />
    {/if}
  {/if}
  {#snippet foot()}<p>{recover ? auth.recoverHow() : m.ssoLater()}</p>{/snippet}
</AuthCard>
