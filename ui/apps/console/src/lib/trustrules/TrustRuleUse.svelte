<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- How a job signs in under one rule: the audience it must ask for, and an example to paste. Neither is secret. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { organizationQuery } from "#lib/frame/organization.ts";
  import * as m from "#lib/i18n/gen/trustrules.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { audience, example, ruleName, type TrustRule } from "#lib/trustrules/model.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let { rule, servicePrincipal, onclose }: { rule: TrustRule; servicePrincipal: string; onclose: () => void } =
    $props();

  const organization = createQuery(() => organizationQuery());
  const aud = $derived(organization.data && audience(location.origin, organization.data.id));
  const text = $derived(aud && example(rule, location.origin, aud, servicePrincipal));
  const id = $props.id();

  let copied = $state<"audience" | "example" | undefined>();
  async function copy(what: "audience" | "example", value: string) {
    try {
      await navigator.clipboard.writeText(value);
      copied = what;
    } catch {
      // No clipboard (an insecure origin, a denied permission): the text is on the page to select by hand.
    }
  }
</script>

<div class="k-card stack" role="group" aria-labelledby="{id}-t">
  <div class="t-head">
    <h3 id="{id}-t">{m.useTitle({ name: ruleName(rule) })}</h3>
    <button class="k-btn k-btn--sm" onclick={onclose}>{m.close()}</button>
  </div>
  <p>{m.useIntro()}</p>
  {#if organization.isError}
    <ErrorState error={organization.error} onRetry={() => organization.refetch()} />
  {:else if aud && text}
    <div class="k-field">
      <label for="{id}-aud">{m.audience()}</label>
      <div class="t-secret-row">
        <input
          id="{id}-aud"
          class="k-input mono"
          readonly
          value={aud}
          aria-describedby="{id}-aud-h"
          onfocus={(e) => e.currentTarget.select()}
        />
        <button class="k-btn" onclick={() => copy("audience", aud)}>
          <Icon name={copied === "audience" ? "check" : "copy"} />
          {copied === "audience" ? m.copied() : m.copyAudience()}
        </button>
      </div>
      <p class="help" id="{id}-aud-h">{m.audienceHelp()}</p>
    </div>
    <div>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre class="k-code" tabindex="0" role="region" aria-label={m.example()}>{text}</pre>
    </div>
    <div>
      <button class="k-btn" onclick={() => copy("example", text)}>
        <Icon name={copied === "example" ? "check" : "copy"} />
        {copied === "example" ? m.copied() : m.copyExample()}
      </button>
    </div>
  {:else}
    <Loading lines={3} />
  {/if}
</div>
