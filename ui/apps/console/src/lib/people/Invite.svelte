<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Invite people: their addresses, one role for all of them and, if wanted, the first data they can use. One request per
     person, in order, so each answer is that person's own; then the links, each shown once. It stays on the page after
     it was first opened, with what was typed. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/invitepeople.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import { mayArrive, reasonOf } from "#lib/mail/reason.ts";
  import CopyLink from "./CopyLink.svelte";
  import DataFields from "./DataFields.svelte";
  import { giveData, type Gift } from "./give.ts";
  import LinkToSend from "./LinkToSend.svelte";
  import { joinSteps, joinStepWord, MAX_LINES, parseLines } from "./adding.ts";
  import { type AddedPerson, addRoleWord, type NewPerson, personQuery } from "./model.ts";
  import { placesOf, placesQuery } from "#lib/people/places.ts";

  let { open = $bindable(false) }: { open?: boolean } = $props();

  type Role = "viewer" | "operator" | "admin";
  type Refused = { person: NewPerson; what: string; reason: string };

  const client = useQueryClient();
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // A role can be given everywhere, data only where the caller is a member: their row and their teams say where.
  const every = createQuery(() => placesQuery());
  const me = createQuery(meQuery);
  const row = createQuery(() => ({ ...personQuery(me.data?.id ?? ""), enabled: me.data !== undefined }));
  const teams = createQuery(() => teamsQuery());
  const own = $derived(row.data && teams.data ? placesOf(row.data, teams.data) : undefined);
  // Until the frame has read whether there are several, nothing is chosen for the person.
  const places = $derived(own && severalWorkspaces() !== undefined ? every.data : undefined);
  // The frame's list can be older than this one.
  const several = $derived(severalWorkspaces() === true || (places?.length ?? 0) > 1);
  const unread = $derived(places ? undefined : [every, me, row, teams].find((q) => q.isError));

  let text = $state("");
  let role = $state<Role>("viewer");
  let where = $state("");
  let gift = $state.raw<Gift>();
  let giftReady = $state(true);
  let sent = $state(false);
  const place = $derived(several ? places?.find((w) => w.id === where) : places?.[0]);
  const givesData = $derived(place !== undefined && own?.some((w) => w.id === place.id) === true);
  const parsed = $derived(parseLines(text));
  const problem = $derived.by(() => {
    if (parsed.errors.length > 0)
      return parsed.errors
        .slice(0, 3)
        .map((e) => m.badAddress({ text: e.text, reason: e.reason }))
        .join(" · ");
    if (parsed.people.length === 0) return m.emailRequired();
    if (parsed.people.length > MAX_LINES) return m.tooMany({ count: parsed.people.length, max: MAX_LINES });
    return undefined;
  });

  let progress = $state(0);
  let added = $state.raw<AddedPerson[]>([]);
  let failed = $state.raw<Refused[]>([]);
  let unjoined = $state.raw<Refused[]>([]);
  let readyOpen = $state(false);
  let copied = $state(false);

  type Sent = {
    people: NewPerson[];
    ws?: { id: string; name: string } | undefined;
    role: Role;
    gift?: Gift | undefined;
  };
  /** What the person was given after they were added; what did not work is told, and the rest goes on. */
  async function join(person: NewPerson, principal: string, { ws, role, gift }: Sent): Promise<Refused[]> {
    if (!ws) return [];
    const out: Refused[] = [];
    for (const step of joinSteps({ teams: [], workspace: ws, role })) {
      try {
        if (step.kind === "workspace")
          body(await api.POST("/api/v1/w/{ws}/members", { params: { path: { ws: ws.id } }, body: { principal } }));
        else if (step.kind === "role")
          body(
            await api.PUT("/api/v1/w/{ws}/role-bindings/{principal}", {
              params: { path: { ws: ws.id, principal } },
              body: { roles: [step.role] },
            }),
          );
      } catch (e) {
        out.push({ person, what: joinStepWord(step, several), reason: reason(e) });
        // A role and data need the membership.
        if (step.kind === "workspace") return out;
      }
    }
    if (gift)
      try {
        await giveData(client, ws.id, gift, principal, true);
      } catch (e) {
        out.push({ person, what: m.whatData({ name: gift.target.name }), reason: reason(e) });
      }
    return out;
  }

  // The answers carry one-use links: kept in `added` while the window shows them, in no mutation.
  const invite = createMutation(() => ({
    ...SECRET,
    mutationFn: async (all: Sent) => {
      const result = { ok: [] as AddedPerson[], bad: [] as Refused[], unjoined: [] as Refused[] };
      progress = 0;
      for (const person of all.people) {
        try {
          const one = body(await api.POST("/api/v1/org/people", { body: person }));
          result.ok.push(one);
          result.unjoined.push(...(await join(person, one.person.id, all)));
        } catch (e) {
          result.bad.push({ person, what: "", reason: reason(e) });
        }
        progress++;
      }
      return result;
    },
    onMutate: () => {
      failed = [];
      unjoined = [];
    },
    onSuccess: (result) => {
      failed = result.bad;
      unjoined = result.unjoined;
      added = result.ok;
      copied = false;
      sent = false;
      // The ones that failed stay in the field, to fix and send again.
      text = result.bad.map(({ person }) => `${person.name} <${person.email}>`).join(", ");
      if (result.ok.length > 0) {
        open = false;
        readyOpen = true;
      }
      invite.reset();
    },
    onSettled: (_data, _error, { ws }) =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.personAll() }),
        // The Access page's reads are cached under the name its links use; `{ws}` takes the id or the name.
        ...(ws ? [ws.id, ws.name] : []).flatMap((at) => [
          client.invalidateQueries({ queryKey: keys.accessMembers(at) }),
          client.invalidateQueries({ queryKey: keys.accessRoles(at) }),
          client.invalidateQueries({ queryKey: keys.grantAll(at) }),
        ]),
      ]),
  }));

  function submit() {
    sent = true;
    if (!places || problem || (givesData && !giftReady)) return;
    invite.mutate({ people: parsed.people, ws: place, role, gift: givesData ? gift : undefined });
  }

  const until = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), day: "numeric", month: "long" }).format(
      Date.parse(added[0]?.invitation.expires_at ?? "") || 0,
    ),
  );
  // What became of the emails, where a mail server is set up.
  const emailed = $derived(added.filter((a) => a.invitation.email.outcome === "sent").length);
  const allSent = $derived(added.length > 0 && emailed === added.length);
  const lead = $derived.by(() => {
    if (allSent) return m.sendSent({ date: until });
    return emailed > 0 ? m.sendRest({ date: until }) : m.sendAll({ date: until });
  });
  function emailLine({ outcome, reason: why }: AddedPerson["invitation"]["email"]): string | undefined {
    if (outcome === "sent") return m.lineSent();
    if (outcome !== "failed") return undefined;
    return mayArrive(why) ? m.lineLate() : m.lineNotSent({ reason: reasonOf(why).what });
  }
  async function copyAll() {
    const all = added.map((a) => m.copyAllLine({ name: a.person.name, email: a.person.email, url: a.invitation.url }));
    try {
      await navigator.clipboard.writeText(all.join("\n"));
      copied = true;
    } catch {
      // No clipboard: the links are there to select by hand.
    }
  }
</script>

{#snippet refusals()}
  {#if failed.length > 0}
    <div class="k-callout k-callout--err" role="alert">
      <Icon name="err" />
      <div>
        <p>{m.failed({ count: failed.length })}</p>
        <ul class="g-lines">
          {#each failed as f (f.person.email)}<li>
              {m.failedLine({ email: f.person.email, reason: f.reason })}
            </li>{/each}
        </ul>
      </div>
    </div>
  {/if}
  {#if unjoined.length > 0}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <div>
        <p>{m.joinFailed()}</p>
        <ul class="g-lines">
          {#each unjoined as f, i (i)}
            <li>{m.joinFailedLine({ email: f.person.email, what: f.what, reason: f.reason })}</li>
          {/each}
        </ul>
      </div>
    </div>
  {/if}
{/snippet}

<FormDialog
  bind:open
  look="window"
  title={m.title()}
  action={invite.isPending
    ? m.making({ done: progress, count: invite.variables?.people.length ?? 0 })
    : m.make({ count: Math.max(1, parsed.people.length) })}
  busy={invite.isPending || !places}
  locked={invite.isPending}
  onsubmit={submit}
>
  <Field label={m.email()} hint={m.emailHint()} error={sent ? problem : undefined}>
    {#snippet control(at)}
      <!-- More lines than one only when a list is pasted: Enter sends the form, as in any field of one line. -->
      <textarea
        class="k-textarea g-emails"
        rows="1"
        {...at}
        bind:value={text}
        inputmode="email"
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        onkeydown={(e) => {
          if (e.key !== "Enter" || e.shiftKey || e.isComposing) return;
          e.preventDefault();
          e.currentTarget.form?.requestSubmit();
        }}></textarea>
    {/snippet}
  </Field>
  {#if unread}
    <ErrorState read error={unread.error} onRetry={() => unread.refetch()} />
  {:else if !places}
    <Loading lines={3} />
  {:else}
    {#if several && places.length > 0}
      <Field label={m.where()}>
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select class="k-select" {...at} bind:value={where}>
              <option value="">{m.nowhere()}</option>
              {#each places as w (w.id)}<option value={w.id}>{w.name}</option>{/each}
            </select><Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
    {/if}
    {#if place}
      <Radios
        label={m.role()}
        options={[
          { value: "viewer", label: addRoleWord("viewer"), line: m.viewerLine() },
          { value: "operator", label: addRoleWord("operator"), line: m.operatorLine() },
          { value: "admin", label: addRoleWord("admin"), line: m.adminLine() },
        ]}
        bind:value={role}
      />
      {#if givesData}<DataFields ws={place.id} bind:gift bind:ready={giftReady} {sent} />{/if}
    {:else}
      <p class="muted">{m.noRole()}</p>
    {/if}
  {/if}
  {#snippet notice()}{#if open}{@render refusals()}{/if}
    {#if invite.isError}<ErrorState error={invite.error} />{/if}{/snippet}
</FormDialog>

<FormDialog
  bind:open={readyOpen}
  look="small"
  quiet={!allSent}
  other={null}
  title={allSent ? m.readyAllSent({ count: added.length }) : m.ready({ count: added.length })}
  action={m.done()}
  onsubmit={() => (readyOpen = false)}
  onclose={() => (added = [])}
>
  {#if added.length === 1 && added[0]}
    <LinkToSend
      code={added[0].invitation}
      name={added[0].person.name}
      email={added[0].person.email}
      label={m.linkFor({ name: added[0].person.name })}
      date={until}
      invitation
      note={m.once()}
    />
  {:else if added.length > 1}
    <p>{lead}</p>
    <ul class="g-links">
      {#each added as a (a.person.id)}
        <li>
          <span class="k-label">{a.person.email}</span>
          <CopyLink url={a.invitation.url} label={m.linkFor({ name: a.person.name })} />
          {#if emailLine(a.invitation.email)}<p class="help">{emailLine(a.invitation.email)}</p>{/if}
        </li>
      {/each}
    </ul>
    <button type="button" class={["k-btn", !allSent && "k-btn--primary"]} onclick={copyAll}>
      <Icon name={copied ? "check" : "copy"} />{copied ? m.copied() : m.copyAll()}
    </button>
  {/if}
  {#if added.length !== 1}<p class="muted">{m.onceAll()}</p>{/if}
  {#if readyOpen}{@render refusals()}{/if}
</FormDialog>
