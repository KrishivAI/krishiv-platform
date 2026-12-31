<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The backups made, newest first: when, why it failed or why it was made, and its size. -->
<script lang="ts">
  import { diskSize, durationText } from "#lib/format.ts";
  import * as own from "#lib/i18n/gen/backupspage.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { joined } from "#lib/settings/joined.ts";
  import type { IconName } from "#lib/ui/icons.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { failureText, stateText, targetText, tookMs, triggerText, whenText, type Backup } from "./backups.ts";

  let { backups }: { backups: Backup[] } = $props();

  const when = (iso: string) => whenText(iso, locale(), timeZone());
  const ICONS: Partial<Record<string, IconName>> = { complete: "check", failed: "err" };
  function line(b: Backup): string {
    const took = tookMs(b);
    const why = joined([triggerText(b.trigger), b.target === "install" ? "" : targetText(b.target)]);
    if (b.state !== "complete") return failureText(b) ?? why;
    return joined([
      why,
      took === undefined ? "" : own.took({ time: durationText(took, locale()) }),
      b.verified_at ? own.tested({ time: when(b.verified_at) }) : "",
    ]);
  }
</script>

<ul class="k-list k-list--facts k-list--tabs" aria-label={own.listLabel()}>
  {#each backups as b (b.id)}
    <ListRow
      icon={ICONS[b.state] ?? "hist"}
      tone={b.state === "failed" ? "err" : undefined}
      name={when(b.requested_at)}
      line={line(b)}
      end={b.state === "complete" && b.size_bytes != null ? diskSize(b.size_bytes, locale()) : stateText(b.state)}
    />
  {/each}
</ul>
