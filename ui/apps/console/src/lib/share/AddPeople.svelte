<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Add people in the Share dialog: a search of the workspace's people, teams, service principals and agents, several
     at once, with one level. Each person is one call: whoever fails stays picked and is named, the others have it. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { kindWord } from "#lib/access/members.ts";
  import { PICKER_LIMIT } from "#lib/access/model.ts";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/share.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { rememberShareLevel, shareLevel } from "#lib/prefs.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { shareKeys } from "./keys.ts";
  import { agentLevels, kindOf, levelsOf, type Level } from "./levels.ts";
  import { levelText, levelWord } from "./words.ts";
  import { share } from "./write.ts";

  type Choice = components["schemas"]["PrincipalChoice"];
  let {
    ws,
    object,
    taken,
    refresh,
  }: {
    ws: string;
    object: string;
    /** The ids of the owner and of everyone with direct access: their level is changed in the list. */
    taken: readonly string[];
    refresh: () => Promise<unknown>;
  } = $props();
  const id = $props.id();
  const kind = $derived(kindOf(object));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  let q = $state("");
  let debounced = $state("");
  let picked = $state.raw<Choice[]>([]);
  let missing = $state("");
  let said = $state("");
  let field: HTMLInputElement | undefined = $state();
  $effect(() => {
    const value = q.trim();
    const timer = setTimeout(() => (debounced = value), 150);
    return () => clearTimeout(timer);
  });
  const search = createQuery(() => ({
    queryKey: shareKeys.search(ws, debounced),
    queryFn: async () =>
      body(await api.GET("/api/v1/w/{ws}/principals", { params: { path: { ws }, query: { q: debounced } } })).items,
    enabled: debounced !== "",
  }));
  const found = $derived(debounced === "" ? [] : (search.data ?? []));
  const choices = $derived([...picked.filter((p) => !found.some((f) => f.id === p.id)), ...found]);
  // No second try of a failed read from here: the page below may wait for the same report (AreaHead.svelte).
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));

  const levels = $derived(levelsOf(kind));
  const agents = $derived(picked.some((p) => p.kind === "agent"));
  const allowed = $derived(agents ? agentLevels(kind) : levels);
  let wanted = $state<Level | undefined>(untrack(() => levels.find((l) => l === shareLevel(kind))));
  /** What was asked for or, where an agent may not have it, the strongest it may. */
  const level = $derived.by(() => {
    const want = wanted ?? (levels.includes("view") ? "view" : levels[0]);
    return want !== undefined && allowed.includes(want) ? want : allowed.at(-1);
  });

  /** Who gets it, named before anything is shared. */
  const pickedNames = $derived(new Intl.ListFormat(locale()).format(picked.map((p) => p.name)));

  function pick(choice: Choice, on: boolean) {
    missing = "";
    picked = on ? [...picked, choice] : picked.filter((p) => p.id !== choice.id);
  }

  const add = createMutation(() => ({
    mutationFn: async ({ people, level }: { people: Choice[]; level: Level }) => {
      const answers = await Promise.allSettled(people.map((p) => share(ws, object, p.id, level)));
      return people.map((who, i) => ({ who, answer: answers[i] as PromiseSettledResult<unknown> }));
    },
    onMutate: () => (said = ""),
    onSuccess: (results) => {
      const shared = results.filter((r) => r.answer.status === "fulfilled").map((r) => r.who);
      picked = picked.filter((p) => !shared.some((s) => s.id === p.id));
      if (shared.length > 0) said = m.added({ names: shared.map((p) => p.name).join(", ") });
      if (picked.length === 0) q = "";
      field?.focus();
    },
    onSettled: refresh,
  }));
  const failed = $derived(
    (add.data ?? []).flatMap(({ who, answer }) =>
      answer.status === "rejected" ? [{ who, error: answer.reason }] : [],
    ),
  );

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (add.isPending) return;
    if (picked.length === 0) {
      missing = m.addRequired();
      field?.focus();
    } else if (level !== undefined) add.mutate({ people: picked, level });
  }
</script>

<form class="stack" onsubmit={submit} aria-label={m.addTitle()} novalidate>
  {#each failed as f (f.who.id)}
    <ErrorState error={f.error} title={m.addFailed({ names: f.who.name, reason: reason(f.error) })} />
  {/each}
  <div class="k-field" class:k-field--error={missing}>
    <label for="{id}-q">{m.addLabel()}</label>
    <input
      id="{id}-q"
      class="k-input"
      type="search"
      bind:this={field}
      bind:value={q}
      autocomplete="off"
      spellcheck="false"
      aria-invalid={missing ? "true" : undefined}
      aria-describedby={missing ? `${id}-e ${id}-h` : `${id}-h`}
    />
    <p class="help" id="{id}-h">{m.addHelp()}</p>
    {#if missing}<p class="k-field-msg" id="{id}-e">{missing}</p>{/if}
  </div>
  {#if debounced !== "" && search.isPending}
    <Loading lines={1} />
  {:else if debounced !== "" && search.isError}
    <ErrorState error={search.error} onRetry={() => search.refetch()} />
  {/if}
  <p class="muted" role="status">
    {#if debounced !== "" && search.isSuccess && found.length === 0}{m.addNone({ ws })}
    {:else if found.length >= PICKER_LIMIT}{m.addMore()}
    {:else}{said}{/if}
  </p>
  {#if debounced !== "" && search.isSuccess && found.length === 0 && caps.data?.menu.includes("access")}
    <p><a href={resolve("/(app)/w/[ws]/access", { ws })}>{m.addPeoplePage()}</a></p>
  {/if}
  {#if choices.length > 0}
    <fieldset class="sh-choices">
      <legend class="k-label">{m.addChoices()}</legend>
      {#each choices as p (p.id)}
        {@const has = taken.includes(p.id)}
        <label class="k-check">
          <input
            type="checkbox"
            checked={picked.some((c) => c.id === p.id)}
            disabled={has || add.isPending}
            onchange={(e) => pick(p, e.currentTarget.checked)}
          />
          <span>{p.name} <span class="muted">{has ? m.addHas() : (p.email ?? kindWord(p.kind))}</span></span>
        </label>
      {/each}
    </fieldset>
  {/if}
  {#if picked.length > 0}
    <div class="k-field">
      <label for="{id}-l">{m.level()}</label>
      <span class="k-select-wrap">
        <select
          id="{id}-l"
          class="k-select"
          value={level}
          disabled={level === undefined}
          aria-describedby="{id}-ld"
          onchange={(e) => {
            wanted = e.currentTarget.value as Level;
            rememberShareLevel(kind, wanted);
          }}
        >
          {#each levels as l (l)}<option value={l} disabled={!allowed.includes(l)}>{levelWord(l)}</option>{/each}
        </select><Icon name="cd" small />
      </span>
      <p class="help" id="{id}-ld">
        {level === undefined ? m.addAgentNone() : m.addGets({ names: pickedNames, what: levelText(kind, level) })}
        {#if agents && level !== undefined}{m.addAgent()}{/if}
      </p>
    </div>
  {/if}
  <div>
    <button class="k-btn k-btn--primary" disabled={add.isPending || (picked.length > 0 && level === undefined)}>
      {add.isPending ? m.adding() : m.add()}
    </button>
  </div>
</form>
