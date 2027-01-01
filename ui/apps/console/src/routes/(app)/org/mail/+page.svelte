<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The mail server the installation sends with, `/org/mail`, a narrow form as drawn. Save is one `PUT` with
     `If-Match`, on the version read when the first field was touched: a change made elsewhere meets its `412`, is said,
     and keeps what is typed. The password never comes back: an empty field keeps the stored one, which belongs to its
     host, port and user name, so another of those asks for it again; and a typed one goes only to those it was typed for,
     so one of them changed elsewhere clears it. Once it is set, a test goes to the caller's own
     address and the server can be removed. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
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
    type Place,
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

  const saved = $derived(mail.data ?? null);
  // What is typed, over what is saved, and the version it is based on.
  let edits = $state<Partial<MailValues>>({});
  let version = $state<number>();
  // Every place the page named while the password was typed: it goes to a server only when that is all of them.
  let typedFor = $state.raw<readonly Place[]>([]);
  let cleared = $state(false);
  let refused = $state<MailProblems>({});
  let sent = $state(false);
  let general = $state("");
  let failed = $state<unknown>();
  let done = $state("");
  let said = $state<HTMLElement>();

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

  function type(f: MailField, text: string) {
    version ??= saved?.version ?? 0;
    edits[f] = text;
    // A refresh can change the place between two letters, or before another password is pasted over the first: which
    // of the places is meant is then not known.
    if (f === "password") {
      const now = placeOf(values);
      if (text === "") typedFor = [];
      else if (!typedFor.some((p) => samePlace(p, now))) typedFor = [...typedFor, now];
    } else if (f === "host" || f === "port" || f === "username") typedFor = typedFor.map((p) => ({ ...p, [f]: text }));
    delete refused[f];
    done = "";
  }
  function forget() {
    edits = {};
    version = undefined;
    typedFor = [];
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

  // The password is in the variables: none of it stays in the mutation (#lib/api/secret.ts).
  const save = createMutation(() => ({
    ...SECRET,
    mutationFn: async ({ server, on }: { server: NewMailServer; on: number }) =>
      body(await api.PUT("/api/v1/org/mail", { params: { header: ifMatch(on) }, body: server })),
    onSuccess: async (now: MailServer) => {
      await client.cancelQueries({ queryKey: mailQuery().queryKey });
      client.setQueryData(mailQuery().queryKey, now);
      forget();
      save.reset();
      await say(m.saved());
    },
    onError: async (error: unknown) => {
      if (error instanceof ApiError && (error.status === 412 || error.status === 404)) {
        const read = await mail.refetch();
        if (read.isSuccess) {
          version = read.data?.version ?? 0;
          const now = { ...savedValues(read.data ?? null), ...edits };
          const moved = typedFor.some((p) => !samePlace(p, now));
          if (moved) {
            delete edits.password;
            typedFor = [];
            cleared = true;
          }
          if (!read.data) general = m.staleGone();
          else general = moved ? m.staleCleared() : m.stale();
        } else failed = error;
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
    if (saved && !changed && !again) return say(m.saved());
    sent = true;
    if (Object.keys(wrong).length === 0) {
      const ok = await save
        .mutateAsync({ server: toSend(values), on: version ?? saved?.version ?? 0 })
        .then(() => true)
        .catch(() => false);
      if (ok) return;
    }
    refusedIn = form;
  }

  function ongone() {
    client.setQueryData(mailQuery().queryKey, null);
    general = m.testGone();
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
    <PageHead title={m.title()} {back} lead={mail.isSuccess ? (saved ? m.leadSet() : m.leadNew()) : undefined} />
    {#if mail.isPending}
      <Loading lines={5} />
    {:else if forbidden}
      <Empty heading={2} title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
    {:else if mail.isError && mail.data === undefined}
      <ErrorState read error={mail.error} onRetry={() => mail.refetch()} />
    {:else}
      {#if done}
        <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={said}>
          <Icon name="check" />{done}
        </div>
      {/if}
      {#if saved}
        {#key saved.version}<TestRow {changed} {ongone} />{/key}
      {/if}
      <form aria-label={m.formLabel()} novalidate onsubmit={submit}>
        {#if general}<div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{general}</div>{/if}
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
