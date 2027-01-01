<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The mail server the installation sends with, `/org/mail`, a narrow form as drawn. The form
     keeps the server it was filled from: a change made elsewhere is said, and shown when the person asks for it or Save
     (one `PUT` with `If-Match`) meets its `412`; what is typed stays. The password never comes back: an empty field keeps
     the stored one, which belongs to its host, port and user name, so another of those asks for it again; and a typed one
     goes only to those it was typed for, so one of them changed elsewhere clears it. Once it is set, a test goes to the caller's own
     address and the server can be removed. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick, untrack } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import { backTo } from "#lib/frame/back-to.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/mail.ts";
  import {
    ENCRYPTIONS,
    encryptionWord,
    keepsPassword,
    liveProblems,
    MAIL_FIELDS,
    type MailField,
    type MailProblems,
    type MailValues,
    type NewMailServer,
    placeOf,
    PORTS,
    problemsOf,
    refusedFields,
    samePlace,
    savedValues,
    toSend,
  } from "#lib/mail/form.ts";
  import { MAIL_EVENTS, type MailServer, mailQuery } from "#lib/mail/query.ts";
  import TestRow from "#lib/mail/TestRow.svelte";
  import { workspacesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import "#lib/signin/signin.css";
  import "#lib/mail/mail.css";

  const mail = createQuery(() => mailQuery());
  const client = useQueryClient();
  const id = $props.id();
  const spaces = createQuery(() => workspacesQuery());
  const back = $derived.by(() => {
    const ws = backTo(spaces.data);
    return {
      href: ws === undefined ? resolve("/(app)/org") : resolve("/(app)/w/[ws]/settings", { ws }),
      label: frame.areaOrganization(),
    };
  });
  const forbidden = $derived(mail.error instanceof ApiError && mail.error.status === 403);
  $effect(() => {
    if (mail.isSuccess) return getLive()?.watch(MAIL_EVENTS);
  });

  // The server the form was filled from. A later read never changes it by itself: a password would be typed for the
  // host the person saw, and go to another.
  let base = $state.raw<MailServer | null>();
  // The newest version the form was filled from or that was removed here; a removed server's stays behind, and no later one has it again.
  let seen = $state(0);
  const ready = $derived(base !== undefined);
  $effect.pre(() => {
    // What an earlier page read may be old: the form waits for the read that is on its way.
    if (base === undefined && mail.data !== undefined && !mail.isFetching) hold(mail.data);
  });
  function hold(now: MailServer | null, removed = 0) {
    seen = Math.max(seen, removed, now?.version ?? untrack(() => base?.version) ?? 0);
    base = now;
  }
  const saved = $derived(base ?? null);
  // What is typed, over what is saved.
  let edits = $state<Partial<MailValues>>({});
  let cleared = $state(false);
  let refused = $state<MailProblems>({});
  let sent = $state(false);
  let general = $state("");
  let failed = $state<unknown>();
  let done = $state("");
  let said = $state<HTMLElement>();
  let warned = $state<HTMLElement>();

  const values = $derived<MailValues>({ ...savedValues(saved), ...edits });
  const changed = $derived(MAIL_FIELDS.some((f) => values[f] !== savedValues(saved)[f]));
  // A cleared password is asked for, also where the stored one would do: the person meant to set another.
  const again = $derived(cleared && values.password === "" && values.username.trim() !== "");
  const wrong = $derived<MailProblems>({
    ...problemsOf(saved, values),
    ...(again ? { password: m.passwordCleared() } : {}),
  });
  const problems = $derived<MailProblems>({
    ...refused,
    ...(sent ? wrong : liveProblems(saved, values)),
  });
  const keeps = $derived(!again && keepsPassword(saved, values));
  // One set by another client may be none the console offers.
  const offered = (known: readonly string[], now: string) => (known.includes(now) ? known : [...known, now]);

  // Somebody else's change since; the answer to the form's own is on its way into the cache.
  const newer = $derived.by(() => {
    const now = mail.data;
    if (base === undefined || now === undefined || save.isPending) return false;
    return now === null ? base !== null : now.version > seen;
  });

  function type(f: MailField, text: string) {
    edits[f] = text;
    delete refused[f];
    done = "";
  }
  function forget() {
    edits = {};
    cleared = false;
    refused = {};
    sent = false;
    general = "";
    failed = undefined;
  }
  async function say(text: string) {
    done = text;
    await tick(); // the button that did it was disabled, or is gone: the focus goes to what it did
    said?.focus();
  }
  /** The form goes over to the server as it is now, with what is typed on top, and says so. */
  function take(now: MailServer | null) {
    const typed = Object.keys(edits).length > 0;
    const before = placeOf(values);
    hold(now);
    const moved = values.password !== "" && !samePlace(before, placeOf(values));
    if (moved) {
      delete edits.password;
      cleared = true;
    }
    done = "";
    failed = undefined;
    if (now === null) general = typed ? m.staleGone() : m.testGone();
    else if (moved) general = m.staleCleared();
    else general = typed ? m.stale() : m.staleShown();
  }
  async function showNewer() {
    take(mail.data ?? null);
    await tick(); // its button is gone
    warned?.focus();
  }

  // The password is in the variables: none of it stays in the mutation (#lib/api/secret.ts).
  const save = createMutation(() => ({
    ...SECRET,
    mutationFn: async ({ server, on }: { server: NewMailServer; on: number }) =>
      body(await api.PUT("/api/v1/org/mail", { params: { header: ifMatch(on) }, body: server })),
    onSuccess: async (now: MailServer) => {
      await client.cancelQueries({ queryKey: mailQuery().queryKey });
      client.setQueryData(mailQuery().queryKey, now);
      hold(now);
      forget();
      save.reset();
      await say(m.saved());
    },
    onError: async (error: unknown) => {
      if (error instanceof ApiError && (error.status === 412 || error.status === 404)) {
        const read = await mail.refetch();
        if (read.isSuccess) take(read.data ?? null);
        else failed = error;
      } else {
        refused = error instanceof ApiError && error.status === 400 ? refusedFields(error, values) : {};
        if (Object.keys(refused).length === 0) failed = error;
      }
      save.reset();
    },
  }));

  // The first field with a message takes the focus once the fields can be used again.
  let refusedIn = $state<HTMLFormElement>();
  $effect(() => {
    const form = refusedIn;
    if (!form || save.isPending) return;
    refusedIn = undefined;
    void tick().then(() => form.querySelector<HTMLElement>("[aria-invalid=true]")?.focus());
  });

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    const form = e.currentTarget as HTMLFormElement;
    general = "";
    failed = undefined;
    refused = {};
    done = "";
    if (saved && !changed && !again) {
      if (newer) return showNewer();
      return say(m.saved());
    }
    sent = true;
    if (Object.keys(wrong).length === 0) {
      const ok = await save
        .mutateAsync({ server: toSend(values), on: saved?.version ?? 0 })
        .then(() => true)
        .catch(() => false);
      if (ok) return;
    }
    refusedIn = form;
  }

  /** A test found no server. Its answer may be late: another may be set by now, so the form goes by what is read. */
  async function ongone(on: number) {
    if (saved?.version !== on) return;
    const read = await mail.refetch();
    if (read.isSuccess && saved?.version === on && read.data?.version !== on) take(read.data ?? null);
  }

  const removeWindow = () => import("#lib/mail/Remove.svelte");
  let removeAsked = $state(false);
  let removeOpen = $state(false);
  // The version the person saw when they asked: a later one is not theirs to remove without a second look.
  let removeOn = $state<number>();
  function askRemove() {
    removeOn = saved?.version;
    removeAsked = removeOpen = true;
  }
  function removed() {
    hold(null, removeOn);
    forget();
    void say(m.removed());
  }
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

{#snippet text(
  f: "host" | "username" | "password" | "from_address" | "from_name",
  label: string,
  hint?: string,
  more: { type?: string; placeholder?: string; autocomplete?: "off" | "new-password" } = {},
)}
  <Field id="{id}-{f}" {label} {hint} error={problems[f]}>
    {#snippet control(at)}
      <input
        class="k-input"
        {...at}
        type={more.type ?? "text"}
        placeholder={more.placeholder}
        autocomplete={more.autocomplete ?? "off"}
        autocapitalize="off"
        spellcheck="false"
        value={values[f]}
        oninput={(e) => type(f, e.currentTarget.value)}
      />
    {/snippet}
  </Field>
{/snippet}
{#snippet choice(f: "port" | "encryption", label: string, options: readonly string[], word: (v: string) => string)}
  <Field id="{id}-{f}" {label} error={problems[f]}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select
          class="k-select"
          {...at}
          aria-describedby={[at["aria-describedby"], `${id}-connection`].filter(Boolean).join(" ")}
          value={values[f]}
          onchange={(e) => type(f, e.currentTarget.value)}
        >
          {#each options as v (v)}<option value={v}>{word(v)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
{/snippet}

<div class="k-page">
  <div class="si-page">
    <PageHead title={m.title()} {back} lead={ready && !forbidden ? (saved ? m.leadSet() : m.leadNew()) : undefined} />
    {#if forbidden}
      <Empty heading={2} title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
    {:else if !ready && !mail.isError}
      <Loading lines={5} />
    {:else if !ready}
      <ErrorState read error={mail.error} onRetry={() => mail.refetch()} />
    {:else}
      {#if done}
        <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={said}>
          <Icon name="check" />{done}
        </div>
      {/if}
      {#if newer}
        <div class="k-callout k-callout--warn" role="alert">
          <Icon name="warn" />
          <span>{mail.data ? m.newer() : m.testGone()}</span>
          <button type="button" class="k-btn k-btn--ghost" onclick={showNewer}>{m.showNewer()}</button>
        </div>
      {/if}
      <!-- A test uses the saved settings, which are then not those shown. -->
      {#if saved && !newer}
        {#key saved.version}<TestRow version={saved.version} {changed} {ongone} />{/key}
      {/if}
      <form aria-label={m.formLabel()} novalidate onsubmit={submit}>
        {#if general}
          <div class="k-callout k-callout--warn" role="alert" tabindex="-1" bind:this={warned}>
            <Icon name="warn" />{general}
          </div>
        {/if}
        {#if failed}<ErrorState error={failed} title={m.saveFailed()} heading={2} />{/if}
        <fieldset class="stack" disabled={save.isPending}>
          {@render text("host", m.host(), undefined, { placeholder: "smtp.example.com" })}
          <div>
            <div class="k-form-row ml-connection">
              {@render choice("port", m.port(), offered(PORTS, values.port), (v) => v)}
              {@render choice("encryption", m.encryption(), offered(ENCRYPTIONS, values.encryption), encryptionWord)}
            </div>
            <p class="help ml-help" id="{id}-connection">{m.connectionHelp()}</p>
          </div>
          {@render text("username", m.username(), saved ? undefined : m.usernameHint())}
          {@render text(
            "password",
            m.password(),
            keeps ? m.passwordKeep() : saved?.has_password ? undefined : m.passwordHint(),
            {
              type: "password",
              autocomplete: "new-password",
              placeholder: keeps ? m.passwordIsSet() : undefined,
            },
          )}
          {@render text("from_address", m.fromAddress(), undefined, {
            type: "email",
            placeholder: "krishiv@example.com",
          })}
          {@render text("from_name", m.fromName(), saved ? undefined : m.fromNameHint())}
        </fieldset>
        <div class="actions--bar">
          <button class="k-btn k-btn--primary" disabled={save.isPending}>
            {save.isPending ? m.saving() : m.save()}
          </button>
        </div>
      </form>
      {#if saved}
        {#snippet remove()}
          <button type="button" class="k-btn k-btn--ghost" onclick={askRemove}>
            {m.remove()}
          </button>
        {/snippet}
        <ul class="k-list k-list--facts ml-remove">
          <ListRow icon="x" name={m.removeName()} line={m.removeLine()} end={remove} />
        </ul>
      {/if}
      {#if removeAsked}
        <Lazy load={removeWindow}>
          {#snippet children(Remove)}
            <Remove bind:open={removeOpen} bind:version={removeOn} onremoved={removed} />
          {/snippet}
        </Lazy>
      {/if}
    {/if}
  </div>
</div>
