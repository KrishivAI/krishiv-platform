<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The fields of a new trust rule, for the window around them to send (`submit`). They follow the provider; a refused
     field takes the focus and says why beside it. What goes out is `ruleBody`'s answer: a pasted private key never
     leaves the browser. What few people set is under "More choices". -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { tick, untrack } from "svelte";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as win from "#lib/i18n/gen/accountwindows.ts";
  import * as m from "#lib/i18n/gen/trustrules.ts";
  import * as tk from "#lib/i18n/gen/tokens.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import { defaultLifetime, lifetimeChoices, SCOPES, scopeWord } from "#lib/tokens/model.ts";
  import {
    type Draft,
    emptyDraft,
    type Field,
    FIELDS,
    GITHUB_EVENTS,
    GITLAB_SOURCES,
    type NewTrustRule,
    type Problems,
    PROVIDERS,
    ruleBody,
    type RuleLife,
    TOKEN_MINUTES,
  } from "#lib/trustrules/model.ts";
  import { providerName } from "#lib/trustrules/rules.ts";
  import Command from "#lib/ui/Command.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let { onsubmit }: { onsubmit: (rule: NewTrustRule) => void } = $props();

  const me = createQuery(meQuery);
  const workspaces = createQuery(() => workspacesQuery());
  const max = $derived(me.data?.max_token_lifetime_days ?? 365);
  const lives = $derived<RuleLife[]>([...lifetimeChoices(max), "never"]);
  const id = $props.id();

  let draft = $state<Draft>(emptyDraft(untrack(() => defaultLifetime(max))));
  let problems = $state<Problems>({});
  let more = $state(false);
  const RARE: readonly Field[] = ["environment", "workflow", "uid", "keys"];

  // A later `/me` can take the chosen lifetime away: fall back to the default.
  $effect(() => {
    if (!lives.includes(draft.life)) draft.life = defaultLifetime(max);
  });

  // Another provider's ids mean nothing here: keep only what every rule has.
  function changeProvider() {
    const { provider, scope, workspace, minutes, life } = draft;
    draft = { ...emptyDraft(life, provider), scope, workspace, minutes };
    problems = {};
  }

  export async function submit() {
    const read = ruleBody($state.snapshot(draft), Date.now());
    if (!("problems" in read)) {
      problems = {};
      onsubmit(read.body);
      return;
    }
    problems = read.problems;
    if (RARE.some((field) => read.problems[field])) more = true;
    await tick();
    const first = FIELDS.find((field) => read.problems[field]);
    document.getElementById(`${id}-${first}`)?.focus();
  }

  const lifeLabel = (life: RuleLife) =>
    life === "never" ? m.noEnd() : life === null ? tk.orgLongest() : tk.days({ count: life });

  const EVENT_TEXT: Record<string, () => string> = {
    push: m.eventPush,
    workflow_dispatch: m.eventManual,
    web: m.eventManual,
    schedule: m.eventSchedule,
    release: m.eventRelease,
    repository_dispatch: m.eventDispatch,
    trigger: m.eventTrigger,
    api: m.eventApi,
  };
</script>

{#snippet field(name: Field, label: string, help: string, { long = false, command = "", copy = "" } = {})}
  {@const problem = problems[name]}
  {@const described = [problem && `${id}-${name}-e`, help && `${id}-${name}-h`].filter(Boolean).join(" ") || undefined}
  <div class="k-field" class:k-field--error={problem}>
    <label for="{id}-{name}">{label}</label>
    {#if long}
      <textarea
        id="{id}-{name}"
        class="k-textarea mono"
        rows="4"
        bind:value={draft[name]}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={problem ? "true" : undefined}
        aria-describedby={described}></textarea>
    {:else}
      <input
        id="{id}-{name}"
        class="k-input mono"
        bind:value={draft[name]}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={problem ? "true" : undefined}
        aria-describedby={described}
      />
    {/if}
    {#if help}<p class="help" id="{id}-{name}-h">{help}</p>{/if}
    {#if command}<Command {command} label={copy} />{/if}
    {#if problem}<p class="k-field-msg" id="{id}-{name}-e">{problem}</p>{/if}
  </div>
{/snippet}

{#snippet startedBy(label: string, key: "event" | "source", usual: string, events: readonly string[])}
  <div class="k-field">
    <label for="{id}-{key}">{label}</label>
    <span class="k-select-wrap">
      <select id="{id}-{key}" class="k-select" bind:value={draft[key]}>
        <option value="">{usual}</option>
        {#each events as event (event)}<option value={event}>{EVENT_TEXT[event]?.() ?? event}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
  </div>
{/snippet}

<div class="stack t-form">
  <div class="k-field">
    <label for="{id}-provider">{win.connectTo()}</label>
    <span class="k-select-wrap">
      <select
        id="{id}-provider"
        class="k-select"
        bind:value={() => draft.provider, (next) => ((draft.provider = next), changeProvider())}
      >
        {#each PROVIDERS as p (p)}<option value={p}>{providerName(p)}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
  </div>

  {#if draft.provider === "github"}
    {@render field("repositoryId", m.repositoryId(), m.repositoryIdHelp(), {
      command: "gh api repos/OWNER/REPO --jq .id",
      copy: m.copyRepositoryId(),
    })}
    {@render field("ownerId", m.ownerId(), m.ownerIdHelp(), {
      command: "gh api repos/OWNER/REPO --jq .owner.id",
      copy: m.copyOwnerId(),
    })}
    {@render field("ref", m.ref(), m.refHelpGithub())}
  {:else if draft.provider === "gitlab"}
    {@render field("issuer", m.issuer(), m.issuerHelpGitlab())}
    {@render field("projectId", m.projectId(), m.projectIdHelp())}
    {@render field("namespaceId", m.namespaceId(), m.namespaceIdHelp())}
    {@render field("ref", m.ref(), m.refHelpGitlab())}
    {#if draft.ref.trim() !== ""}
      <div class="k-field">
        <label for="{id}-refType">{m.refType()}</label>
        <span class="k-select-wrap">
          <select id="{id}-refType" class="k-select" bind:value={draft.refType}>
            <option value="branch">{m.branch()}</option>
            <option value="tag">{m.tag()}</option>
          </select>
          <Icon name="cd" small />
        </span>
      </div>
      <div>
        <label class="k-check">
          <input type="checkbox" bind:checked={draft.anyRef} aria-describedby="{id}-any-ref" />{m.anyRef()}
        </label>
        <p class="help" id="{id}-any-ref">{m.anyRefHelp()}</p>
      </div>
    {/if}
  {:else}
    {@render field("issuer", m.issuer(), m.issuerHelpKubernetes())}
    {@render field("namespace", m.namespace(), "")}
    {@render field("account", m.account(), "")}
  {/if}

  <div class="k-field">
    <label for="{id}-scope">{tk.scope()}</label>
    <span class="k-select-wrap">
      <select id="{id}-scope" class="k-select" bind:value={draft.scope} aria-describedby="{id}-scope-h">
        {#each SCOPES as scope (scope)}<option value={scope}>{scopeWord(scope)}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
    <p class="help" id="{id}-scope-h">{m.scopeHelp()}</p>
  </div>
  <details class="t-more" bind:open={more}>
    <summary>{win.moreChoices()}</summary>
    <div class="stack">
      {#if draft.provider === "github"}
        {@render field("environment", m.environment(), m.environmentHelp())}
        {@render field("workflow", m.workflow(), m.workflowHelp())}
        {@render startedBy(m.event(), "event", m.eventUsualGithub(), GITHUB_EVENTS)}
      {:else if draft.provider === "gitlab"}
        {@render field("environment", m.environment(), m.environmentHelp())}
        {#if draft.environment.trim() !== ""}
          <div>
            <label class="k-check">
              <input
                type="checkbox"
                bind:checked={draft.anyEnvironment}
                aria-describedby="{id}-any-env"
              />{m.anyEnvironment()}
            </label>
            <p class="help" id="{id}-any-env">{m.anyEnvironmentHelp()}</p>
          </div>
        {/if}
        {@render startedBy(m.event(), "source", m.eventUsualGitlab(), GITLAB_SOURCES)}
      {:else}
        {@render field("uid", m.uid(), m.uidHelp())}
        {@render field("keys", m.keys(), m.keysHelp(), { long: true })}
      {/if}
      {#if severalWorkspaces()}
        <div class="k-field">
          <label for="{id}-ws">{m.workspace()}</label>
          <span class="k-select-wrap">
            <select id="{id}-ws" class="k-select" bind:value={draft.workspace} aria-describedby="{id}-ws-h">
              <option value="">{m.allWorkspaces()}</option>
              {#each workspaces.data?.items ?? [] as w (w.id)}<option value={w.id}>{w.name}</option>{/each}
            </select>
            <Icon name="cd" small />
          </span>
          <p class="help" id="{id}-ws-h">{m.workspaceHelp()}</p>
        </div>
      {/if}
      <div class="k-field">
        <label for="{id}-minutes">{m.minutes()}</label>
        <span class="k-select-wrap">
          <select id="{id}-minutes" class="k-select" bind:value={draft.minutes}>
            {#each TOKEN_MINUTES as count (count)}<option value={count}>{m.minutesCount({ count })}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      </div>
      <div class="k-field">
        <label for="{id}-life">{m.life()}</label>
        <span class="k-select-wrap">
          <select id="{id}-life" class="k-select" bind:value={draft.life}>
            {#each lives as life (life)}<option value={life}>{lifeLabel(life)}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      </div>
    </div>
  </details>
</div>
