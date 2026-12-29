<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- People of the organization, `/org/people` (wireframe people.html): the
     list with its state (Invited, Active, Suspended) as words and chips to filter by it, a search by name or email;
     Add people takes one person per line (a list of emails or CSV rows), adds each and shows each invitation link
     once; each row names the person's teams, their workspaces with the role, and their last sign-in; Resend gives an
     invited person a new link (the earlier one stops working); Suspend asks once and keeps the person's jobs
     running with their owner; Restore is one click. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import "#lib/people/people.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { PEOPLE_TEAM_EVENTS } from "#lib/people/state.ts";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/people.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import {
    ADD_ROLE_DEFAULT,
    ADD_ROLES,
    adminWorkspaces,
    type AddedPerson,
    type AddRole,
    addRoleWord,
    filterPeople,
    filterWord,
    lastSignIn,
    MAX_LINES,
    type NewPerson,
    type OneUseCode,
    parseLines,
    peopleQuery,
    type Person,
    personQuery,
    refusal,
    STATE_FILTERS,
    type StateFilter,
    stateCounts,
    stateTone,
    stateWord,
    teamsText,
    joinSteps,
    joinStepWord,
    type Joining,
    workspaceRoles,
  } from "#lib/people/model.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import { teamsQuery } from "#lib/teams/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const several = $derived(severalWorkspaces() === true);

  const list = createQuery(() => peopleQuery());
  $effect(() => getLive()?.watch(PEOPLE_TEAM_EVENTS));
  const me = createQuery(meQuery);
  const client = useQueryClient();
  const id = $props.id();

  const people = $derived(list.data ?? []);
  const counts = $derived(stateCounts(people));
  let chosen = $state<StateFilter>("any");
  let search = $state("");
  const shown = $derived(filterPeople(people, chosen, search));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  // The clock "Today" / "Yesterday" read: a minute tick, so they move past midnight while the page is open.
  let now = $state(new Date());
  $effect(() => {
    const tick = setInterval(() => (now = new Date()), 60_000);
    return () => clearInterval(tick);
  });
  const forbidden = $derived(list.error instanceof ApiError && list.error.status === 403);

  const EXAMPLE = "Meera Kapoor <meera.kapoor@example.com>\nlena.fischer@example.com";
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // Invite: one request per person, in order, so each answer is that person's own (an address already in the
  // organization fails alone); every link is shown once.
  let formOpen = $state(false);
  let formUsed = $state(false);
  const forms = () => import("#lib/ui/forms.ts");
  let lines = $state("");
  let linesError = $state("");
  const parsed = $derived(parseLines(lines));
  let progress = $state(0);
  let added = $state<AddedPerson[]>([]);
  let failed = $state<{ person: NewPerson; reason: string }[]>([]);
  // Teams, a workspace and its role for everyone the add takes: sent after each `201`, since `NewPerson` carries
  // none of them. A person added whose membership failed is listed apart.
  // The list reads the teams too: a role held through a team is not in the person's own row.
  const teamList = createQuery(() => teamsQuery());
  // The caller's own row names every workspace they hold a role in, and their teams: only a workspace's admin adds
  // members there (adminWorkspaces), so those are the workspaces offered, however many the organization has.
  const myRow = createQuery(() => ({ ...personQuery(me.data?.id ?? ""), enabled: formOpen && me.data !== undefined }));
  const wsChoices = $derived(myRow.data && teamList.data ? adminWorkspaces(myRow.data, teamList.data) : []);
  const wsPending = $derived(myRow.isPending || teamList.isPending);
  let joinTeams = $state<string[]>([]);
  let joinWs = $state("");
  let joinRole = $state<AddRole>(ADD_ROLE_DEFAULT);
  // What is chosen under "More options" is named beside it, closed or open: it stays for the next people invited.
  const joinSet = $derived([
    ...(teamList.data ?? []).filter((t) => joinTeams.includes(t.id)).map((t) => t.name),
    ...wsChoices.filter((w) => w.id === joinWs).map((w) => (several ? w.name : m.addWorkspaceOnly())),
  ]);
  let joinFailed = $state<{ person: NewPerson; what: string; reason: string }[]>([]);
  let copied = $state<string | undefined>();
  // Set when the links shown are one Resend's, not an Add's: the callout then names the person.
  let resentTo = $state<string | undefined>();

  // An add or resend answers one-use invitation links: shown once in `added`, kept in no mutation
  // (#lib/api/secret.ts). The two never overlap (each disables the other's button), so neither answer replaces
  // links the other just showed.
  const add = createMutation(() => ({
    ...SECRET,
    mutationFn: async ({ people: toAdd, joining }: { people: NewPerson[]; joining: Joining }) => {
      const ok: AddedPerson[] = [];
      const bad: { person: NewPerson; reason: string }[] = [];
      const unjoined: { person: NewPerson; what: string; reason: string }[] = [];
      const steps = joinSteps(joining);
      progress = 0;
      for (const person of toAdd) {
        let one: AddedPerson;
        try {
          one = body(await api.POST("/api/v1/org/people", { body: person }));
        } catch (e) {
          bad.push({ person, reason: reason(e) });
          progress++;
          continue;
        }
        ok.push(one);
        const principal = one.person.id;
        for (const step of steps) {
          try {
            if (step.kind === "team") {
              body(
                await api.POST("/api/v1/org/teams/{team}/members", {
                  params: { path: { team: step.team } },
                  body: { principal },
                }),
              );
            } else if (step.kind === "workspace") {
              body(
                await api.POST("/api/v1/w/{ws}/members", { params: { path: { ws: step.ws } }, body: { principal } }),
              );
            } else {
              body(
                await api.PUT("/api/v1/w/{ws}/role-bindings/{principal}", {
                  params: { path: { ws: step.ws, principal } },
                  body: { roles: [step.role] },
                }),
              );
            }
          } catch (e) {
            unjoined.push({ person, what: joinStepWord(step, several), reason: reason(e) });
            // A role needs the membership: after a failed join, the workspace's role is not tried.
            if (step.kind === "workspace") break;
          }
        }
        progress++;
      }
      return { ok, bad, unjoined };
    },
    onSuccess: ({
      ok,
      bad,
      unjoined,
    }: {
      ok: AddedPerson[];
      bad: { person: NewPerson; reason: string }[];
      unjoined: { person: NewPerson; what: string; reason: string }[];
    }) => {
      added = ok;
      resentTo = undefined;
      failed = bad;
      joinFailed = unjoined;
      copied = undefined;
      formOpen = false;
      // The ones that failed stay in the box, to fix and add again.
      lines = bad.map((b) => `${b.person.name} <${b.person.email}>`).join("\n");
      add.reset();
    },
    // The people's rows name their teams and workspaces; the teams count their members.
    // The workspace joined lists its members and their roles on its Access page, cached under the name its links
    // use (`{ws}` takes the id or the name, so both are dropped).
    onSettled: (_data, _error, { joining }) =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.personAll() }),
        client.invalidateQueries({ queryKey: keys.teamAll() }),
        client.invalidateQueries({ queryKey: keys.teamMemberAll() }),
        ...(joining.workspace ? [joining.workspace.id, joining.workspace.name] : []).flatMap((ws) => [
          client.invalidateQueries({ queryKey: keys.accessMembers(ws) }),
          client.invalidateQueries({ queryKey: keys.accessRoles(ws) }),
          client.invalidateQueries({ queryKey: keys.grantAll(ws) }),
        ]),
      ]),
  }));

  function openForm() {
    added = [];
    failed = [];
    joinFailed = [];
    done = "";
    add.reset();
    linesError = "";
    formUsed = true;
    formOpen = true;
  }

  function submit() {
    const { people: toAdd, errors } = parsed;
    if (errors.length > 0) {
      linesError = m.linesInvalid();
    } else if (toAdd.length === 0) {
      linesError = m.linesRequired();
    } else if (toAdd.length > MAX_LINES) {
      linesError = m.tooMany({ count: toAdd.length, max: MAX_LINES });
    } else {
      linesError = "";
      const teams = (teamList.data ?? []).filter((t) => joinTeams.includes(t.id));
      const workspace = wsChoices.find((w) => w.id === joinWs);
      add.mutate({ people: toAdd, joining: { teams, workspace, role: joinRole } });
    }
  }

  async function copy(text: string, which: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = which;
    } catch {
      // No clipboard (an insecure origin, a denied permission): the links are on the page to select by hand.
    }
  }

  const allLinks = () =>
    added.map((a) => m.copyAllLine({ name: a.person.name, email: a.person.email, url: a.invitation.url })).join("\n");

  // Suspend asks once, naming the person; Restore does not (it only gives back what Suspend took).
  let suspending = $state<Person | undefined>();
  let suspendOpen = $state(false);
  const confirm = () => import("#lib/computes/Confirm.svelte");
  let done = $state("");
  let actionError = $state<{ name: string; error: unknown } | undefined>();
  // Resend voids the earlier invitation and shows the new link once, in the same callout as an Add's links.
  type Change = { person: Person; to: "suspend" | "restore" | "resend" };
  const change = createMutation(() => ({
    ...SECRET,
    mutationFn: async ({ person, to }: Change) => {
      const path = { params: { path: { person: person.id } } };
      if (to === "suspend") body(await api.POST("/api/v1/org/people/{person}:deactivate", { ...path, body: {} }));
      else if (to === "restore") body(await api.POST("/api/v1/org/people/{person}:reactivate", path));
      else return body(await api.POST("/api/v1/org/people/{person}:reinvite", path));
      return undefined;
    },
    onMutate: () => {
      actionError = undefined;
      done = "";
    },
    onSuccess: (invitation: OneUseCode | undefined, { person, to }: Change) => {
      suspendOpen = false;
      if (to === "resend" && invitation) {
        added = [{ person, invitation }];
        failed = [];
        copied = undefined;
        resentTo = person.name;
      } else done = to === "suspend" ? m.suspended({ name: person.name }) : m.restored({ name: person.name });
      change.reset();
    },
    onError: (error: unknown, { person }: Change) => {
      suspendOpen = false;
      actionError = { name: person.name, error };
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.personAll() }),
  }));

  function askSuspend(p: Person) {
    suspending = p;
    suspendOpen = true;
  }

  // What the row's menu holds: nobody suspends themselves, so the caller's own row has no menu.
  const canSuspend = (p: Person) => p.id !== me.data?.id && (p.state === "active" || p.state === "pending");
  const hasActions = (p: Person) => p.state === "pending" || p.state === "deactivated" || canSuspend(p);
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>
{#snippet actions()}
  <button class="k-btn k-btn--primary" onclick={openForm}><Icon name="plus" />{m.invite()}</button>
{/snippet}

<div class="k-page">
  <PageHead
    title={m.title()}
    lead={list.data ? m.intro({ count: people.length }) : undefined}
    help={m.help()}
    actions={forbidden ? undefined : actions}
  />

  {#if added.length > 0}
    <div class="k-callout k-callout--ok p-links" role="status">
      <Icon name="check" />
      <div class="stack">
        <p>{resentTo === undefined ? m.added({ count: added.length }) : m.resent({ name: resentTo })}</p>
        <ul class="p-link-list">
          {#each added as a (a.person.id)}
            <li>
              <span class="p-who">
                <span class="lead">{a.person.name}</span> <span class="muted">{a.person.email}</span>
              </span>
              <span class="p-link-row">
                <input
                  class="k-input mono"
                  readonly
                  value={a.invitation.url}
                  aria-label={m.linkLabel({ name: a.person.name })}
                  onfocus={(e) => e.currentTarget.select()}
                />
                <button class="k-btn" onclick={() => copy(a.invitation.url, a.person.id)}>
                  <Icon name={copied === a.person.id ? "check" : "copy"} />{copied === a.person.id
                    ? m.copied()
                    : m.copy()}
                </button>
              </span>
            </li>
          {/each}
        </ul>
        <p class="muted">{m.linkExpires({ date: date.format(Date.parse(added[0]?.invitation.expires_at ?? "")) })}</p>
        <div class="p-form-actions">
          {#if added.length > 1}
            <button class="k-btn" onclick={() => copy(allLinks(), "all")}>
              <Icon name={copied === "all" ? "check" : "copy"} />{copied === "all" ? m.copied() : m.copyAll()}
            </button>
          {/if}
          <button class="k-btn k-btn--ghost" onclick={() => (added = [])}>{m.done()}</button>
        </div>
      </div>
    </div>
  {/if}

  {#if failed.length > 0}
    <div class="k-error" role="alert">
      <h3><Icon name="err" />{m.addFailed({ count: failed.length })}</h3>
      <ul>
        {#each failed as f (f.person.email)}
          <li>{m.addFailedLine({ name: f.person.name, email: f.person.email, reason: f.reason })}</li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if joinFailed.length > 0}
    <div class="k-callout k-callout--warn" role="alert">
      <h3><Icon name="warn" />{m.joinFailed({ count: new Set(joinFailed.map((f) => f.person.email)).size })}</h3>
      <ul>
        {#each joinFailed as f, i (i)}
          <li>
            {m.joinFailedLine({ name: f.person.name, email: f.person.email, what: f.what, reason: f.reason })}
          </li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if done}
    <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
  {/if}
  {#if actionError}
    {@const refused = refusal(actionError.error, actionError.name, { named: several })}
    {#if refused}
      <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
    {:else}
      <ErrorState
        error={actionError.error}
        title={m.actionFailed({ name: actionError.name, reason: reason(actionError.error) })}
      />
    {/if}
  {/if}

  {#if list.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if people.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="users" />
  {:else}
    <div class="p-filters">
      <div class="p-chips" role="group" aria-label={m.filterLabel()}>
        {#each STATE_FILTERS as f (f)}
          <button class="k-chip" aria-pressed={chosen === f} onclick={() => (chosen = f)}>
            {filterWord(f)} <span class="v">{counts[f]}</span>
          </button>
        {/each}
      </div>
      <div class="p-search">
        <label class="sr-only" for="{id}-q">{m.search()}</label>
        <input
          id="{id}-q"
          class="k-input"
          type="search"
          bind:value={search}
          placeholder={m.searchPlaceholder()}
          autocomplete="off"
          spellcheck="false"
        />
      </div>
    </div>
    {#if shown.length === 0}
      <Empty title={m.noneMatchTitle()} body={m.noneMatchBody()} icon="search" />
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--rows p-list">
          <thead>
            <tr>
              <th>{m.colName()}</th>
              <th>{m.colState()}</th>
              <th>{m.colTeams()}</th>
              <th class="wide">{several ? m.colWorkspaces() : m.role()}</th>
              <th>{m.colSignIn()}</th>
              <th class="acts"><span class="sr-only">{m.colActions()}</span></th>
            </tr>
          </thead>
          <tbody>
            {#each shown as p (p.id)}
              {@const roles = workspaceRoles(p, teamList.data, several)}
              {@const tone = stateTone(p.state)}
              {@const self = p.id === me.data?.id}
              <tr>
                <td class="lead">
                  <span class="p-who">
                    <span>
                      <a href={resolve("/(app)/org/people/[person]", { person: p.id })}>{p.name}</a>{#if self}<span
                          class="muted"
                        >
                          {m.youAfterName()}
                        </span>{/if}
                    </span>
                    <span class="p-email">
                      {#each p.email.split(/(?=@)/) as part, i (i)}<wbr />{part}{/each}
                    </span>
                  </span>
                </td>
                <td class="state">
                  <span class="p-badges">
                    <span class="k-badge {tone === 'plain' ? 'k-badge--nodot' : `k-badge--${tone}`}">
                      {stateWord(p.state)}
                    </span>
                    {#if p.needs_reset}<span class="k-badge k-badge--warn k-badge--nodot">{m.needsReset()}</span>{/if}
                  </span>
                </td>
                <td data-label={m.colTeams()}>{teamsText(p)}</td>
                <td class="wide" data-label={several ? m.colWorkspaces() : m.role()}>
                  {#if roles.length > 0}
                    <ul class="p-roles">
                      {#each roles as w (w.id)}<li>{w.text}</li>{/each}
                    </ul>
                  {/if}
                </td>
                <td data-label={m.colSignIn()}>{lastSignIn(p, now, date)}</td>
                <td class="acts">
                  {#if hasActions(p)}
                    <MoreMenu name={p.name}>
                      {#snippet items(close)}
                        {#if p.state === "pending"}
                          <button
                            type="button"
                            role="menuitem"
                            disabled={change.isPending || add.isPending}
                            onclick={() => {
                              close();
                              change.mutate({ person: p, to: "resend" });
                            }}
                          >
                            {m.resend()}
                          </button>
                        {/if}
                        {#if p.state === "deactivated"}
                          <button
                            type="button"
                            role="menuitem"
                            disabled={change.isPending || add.isPending}
                            onclick={() => {
                              close();
                              change.mutate({ person: p, to: "restore" });
                            }}
                          >
                            {m.restore()}
                          </button>
                        {/if}
                        {#if canSuspend(p)}
                          <button
                            type="button"
                            role="menuitem"
                            class="danger"
                            disabled={change.isPending}
                            onclick={() => {
                              close();
                              askSuspend(p);
                            }}
                          >
                            {m.suspend()}
                          </button>
                        {/if}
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
  {/if}
</div>

{#if suspending}
  {@const p = suspending}
  <!-- Loaded when the question is first asked. -->
  <Lazy load={confirm}>
    {#snippet children(Confirm)}
      <Confirm
        bind:open={suspendOpen}
        title={m.suspendTitle({ name: p.name })}
        action={m.suspend()}
        danger
        busy={change.isPending}
        onconfirm={() => change.mutate({ person: p, to: "suspend" })}
      >
        <p>{m.suspendBody({ name: p.name })}</p>
      </Confirm>
    {/snippet}
  </Lazy>
{/if}

{#if formUsed}
  <!-- Loaded when the form is first opened; it then stays, with what was typed. -->
  <Lazy load={forms}>
    {#snippet children(ui)}
      <ui.FormDialog
        bind:open={formOpen}
        title={m.formTitle()}
        action={add.isPending
          ? m.adding({ done: progress, count: add.variables?.people.length ?? 0 })
          : parsed.people.length > 0
            ? m.add({ count: parsed.people.length })
            : m.formTitle()}
        busy={add.isPending || change.isPending}
        locked={add.isPending}
        onsubmit={submit}
      >
        <ui.Field label={m.lines()} help={m.linesHelp({ count: MAX_LINES })} error={linesError}>
          {#snippet control(at)}
            <textarea
              class="k-textarea mono"
              rows="5"
              {...at}
              bind:value={lines}
              autocomplete="off"
              spellcheck="false"
              placeholder={EXAMPLE}></textarea>
          {/snippet}
        </ui.Field>
        {#if linesError && parsed.errors.length > 0}
          <ul class="p-line-errors">
            {#each parsed.errors as e (e.line)}
              <li>{m.lineError({ line: e.line, text: e.text, reason: e.reason })}</li>
            {/each}
          </ul>
        {/if}
        <details class="p-more">
          <summary>{m.moreOptions()} <span class="muted">{joinSet.join(" · ")}</span></summary>
          <div class="stack">
            <fieldset class="k-field">
              <legend>{m.addTeams()}</legend>
              {#if teamList.isError}
                <ErrorState read error={teamList.error} />
              {:else if teamList.isPending}
                <Loading />
              {:else if teamList.data.length === 0}
                <p class="muted">{m.addTeamsNone()}</p>
              {:else}
                <div class="p-join-teams">
                  {#each teamList.data as t (t.id)}
                    <label class="k-check"><input type="checkbox" value={t.id} bind:group={joinTeams} />{t.name}</label>
                  {/each}
                </div>
              {/if}
            </fieldset>
            <div class="p-join-ws">
              <div class="k-field">
                <label for="{id}-ws">{m.addWorkspace()}</label>
                <span class="k-select-wrap">
                  <select id="{id}-ws" class="k-select" bind:value={joinWs} disabled={wsPending}>
                    <option value="">{m.addWorkspaceNone()}</option>
                    {#each wsChoices as w (w.id)}
                      <option value={w.id}>{several ? w.name : m.addWorkspaceOnly()}</option>
                    {/each}
                  </select>
                  <Icon name="cd" small />
                </span>
                {#if myRow.isError}
                  <ErrorState error={myRow.error} />
                {/if}
              </div>
              {#if joinWs !== ""}
                <div class="k-field">
                  <label for="{id}-role">{m.addRole()}</label>
                  <span class="k-select-wrap">
                    <select id="{id}-role" class="k-select" bind:value={joinRole}>
                      {#each ADD_ROLES as r (r)}
                        <option value={r}>{addRoleWord(r)}</option>
                      {/each}
                    </select>
                    <Icon name="cd" small />
                  </span>
                </div>
              {/if}
            </div>
          </div>
        </details>
        {#snippet notice()}
          {#if add.isError}<ErrorState error={add.error} />{/if}
        {/snippet}
      </ui.FormDialog>
    {/snippet}
  </Lazy>{/if}
