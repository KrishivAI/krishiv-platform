<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- My tokens, `/me/tokens` (wireframe tokens.html): the person's tokens, New token
     and Revoke, all in `Tokens`. -->
<script lang="ts">
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/tokens.ts";
  import { TOKEN_EVENTS } from "#lib/tokens/model.ts";
  import { MY_TOKENS } from "#lib/tokens/sources.ts";
  import Tokens from "#lib/tokens/Tokens.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  $effect(() => getLive()?.watch(TOKEN_EVENTS));
</script>

<svelte:head><title>{m.title()} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <Tokens
    source={MY_TOKENS}
    texts={{
      scopeHelp: m.scopeHelp(),
      allWorkspaces: m.allWorkspaces(),
      emptyTitle: m.emptyTitle(),
      emptyBody: m.emptyBody(),
      listLabel: m.listLabel(),
      maxLine: m.maxLine,
    }}
  >
    {#snippet head({ open, ready, limit })}
      {#snippet help()}
        <p>{m.helpLogin()}</p>
        {#if limit}<p>{limit}</p>{/if}
      {/snippet}
      <PageHead title={m.title()} lead={m.intro()} {help}>
        {#snippet actions()}
          <button class="k-btn k-btn--primary" disabled={!ready} onclick={open}>
            <Icon name="plus" />{m.newToken()}
          </button>
        {/snippet}
      </PageHead>
    {/snippet}
  </Tokens>
</div>
