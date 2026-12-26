<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's Audit: the records that belong to no workspace (K6), and beside them the
     installation's, which belong to no organization. The address holds the trail and the search. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { installationPage, installationRecord, orgPage, orgRecord } from "#lib/audit/queries.ts";
  import Trail from "#lib/audit/Trail.svelte";
  import * as m from "#lib/i18n/gen/audit.ts";
  import * as trails from "#lib/i18n/gen/audit-trails.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { peopleQuery } from "#lib/people/state.ts";
  import { servicePrincipalsQuery } from "#lib/serviceprincipals/model.ts";
  import { meQuery } from "#lib/session.ts";
  import Icon from "#lib/ui/Icon.svelte";

  const TRAILS = ["organization", "installation"] as const;
  type TrailName = (typeof TRAILS)[number];
  const trail = $derived<TrailName>(
    page.url.searchParams.get("trail") === "installation" ? "installation" : "organization",
  );
  const label = (t: TrailName) => (t === "installation" ? trails.trailInstallation() : trails.trailOrganization());

  /** Goes to a trail, without the other's search: the two hold different records. */
  const open = (t: TrailName) =>
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    goto(resolve("/(app)/org/audit") + (t === "installation" ? "?trail=installation" : ""), { reset: false });

  async function onTabKey(e: KeyboardEvent) {
    const other = trail === "installation" ? "organization" : "installation";
    const keys: Record<string, TrailName | undefined> = {
      ArrowRight: other,
      ArrowLeft: other,
      Home: "organization",
      End: "installation",
    };
    const next = keys[e.key];
    if (!next) return;
    e.preventDefault();
    if (next === trail) return;
    await open(next);
    document.getElementById(`trail-${next}`)?.focus();
  }

  const me = createQuery(() => meQuery());
  // Only for the names the Person field offers: the search works without them.
  const everyone = createQuery(() => peopleQuery());
  const services = createQuery(() => servicePrincipalsQuery());

  const self = $derived(me.data && { id: me.data.id, name: me.data.name });
  const people = $derived(
    [...(everyone.data ?? []), ...(services.data ?? [])]
      .map(({ id, name }) => ({ id, name }))
      .filter((p) => p.id !== self?.id)
      .sort((a, b) => a.name.localeCompare(b.name)),
  );
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

<div class="k-page">
  <div class="k-page-head">
    <h1>{m.title()}</h1>
    <div class="actions">
      <details class="k-help">
        <summary aria-label={m.helpLabel()}><Icon name="info" small /></summary>
        <p>{trail === "installation" ? trails.installationIntro() : m.orgHelp()}</p>
      </details>
    </div>
  </div>
  <div class="k-tabs" role="tablist" aria-label={trails.trailsLabel()}>
    {#each TRAILS as t (t)}
      <button
        class="k-tab"
        role="tab"
        id="trail-{t}"
        aria-selected={trail === t}
        aria-controls="trail-panel"
        tabindex={trail === t ? 0 : -1}
        onclick={() => void open(t)}
        onkeydown={onTabKey}
      >
        {label(t)}
      </button>
    {/each}
  </div>
  <div id="trail-panel" class="panel" role="tabpanel" aria-labelledby="trail-{trail}">
    {#key trail}
      <Trail
        scope={trail === "installation" ? "/install" : "/org"}
        read={trail === "installation" ? installationPage : orgPage}
        readOne={trail === "installation" ? installationRecord : orgRecord}
        path={resolve("/(app)/org/audit")}
        keep={trail === "installation" ? "trail=installation" : ""}
        people={trail === "installation" ? undefined : people}
        me={self}
      />
    {/key}
  </div>
</div>

<style>
  .panel {
    margin-block-start: var(--space-4);
  }
</style>
