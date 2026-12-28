<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The way back to the workspace, in the top bar of the Admin area and of `/me`. Apart from the frame, so a
     workspace page does not load it (U5's 90 KB); its arrow is here and not in icons.ts for the same reason. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- consolePath (nav.ts) applies the base as resolve() does */
  import { createQuery } from "@tanstack/svelte-query";
  import * as a from "#lib/i18n/gen/admin.ts";
  import { consolePath } from "#lib/nav.ts";
  import { lastWorkspace } from "#lib/prefs.ts";
  import { workspacesQuery } from "#lib/session.ts";
  import { severalWorkspaces } from "./several.svelte.ts";

  const workspaces = createQuery(workspacesQuery);

  // The workspace used last while the person still has it (past the list's first page it cannot be told, and its own
  // page answers), else their first one.
  const backTo = $derived.by((): string | undefined => {
    const list = workspaces.data;
    if (!list) return undefined;
    const last = lastWorkspace();
    if (last !== null && (list.next_page_token || list.items.some((w) => w.name === last))) return last;
    return list.items[0]?.name;
  });
  const words = $derived(
    severalWorkspaces() && backTo !== undefined ? a.backToWorkspace({ ws: backTo }) : a.backToOnlyWorkspace(),
  );
</script>

{#if backTo !== undefined}
  <a class="k-back" href={consolePath(`/w/${encodeURIComponent(backTo)}`)} aria-label={words}>
    <svg class="i sm" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
      <path d="M19 12H5M11 6l-6 6 6 6" />
    </svg><span class="t">{words}</span>
  </a>
{/if}
