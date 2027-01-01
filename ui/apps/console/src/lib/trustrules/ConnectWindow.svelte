<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Lets GitHub, GitLab or Kubernetes sign in as a service account: a trust rule, then what to put in the job. With
     `rule` it shows only the second part. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import * as ways from "#lib/i18n/gen/accountways.ts";
  import * as win from "#lib/i18n/gen/accountwindows.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { claimLines, createTrustRule, type NewTrustRule } from "./model.ts";
  import { ownIssuer, ruleName, type TrustRule, trustRulesQuery } from "#lib/trustrules/rules.ts";
  import RuleFields from "./RuleFields.svelte";
  import RuleUse from "./RuleUse.svelte";

  let {
    account,
    rule,
    onclose,
  }: { account: { id: string; name: string }; rule?: TrustRule | undefined; onclose: () => void } = $props();

  const client = useQueryClient();
  const id = $props.id();
  let made = $state.raw<TrustRule | undefined>(untrack(() => rule));
  let warning = $state<string | undefined>();
  let formOpen = $state(untrack(() => !rule));
  let useOpen = $state(untrack(() => rule !== undefined));
  let fields = $state<RuleFields | undefined>();

  const connect = createMutation(() => ({
    mutationFn: (sent: NewTrustRule) => createTrustRule(account.id, sent),
    onSuccess: (answer) => {
      made = answer.rule;
      warning = answer.warning ?? undefined;
      formOpen = false;
      useOpen = true;
    },
    onSettled: () => client.invalidateQueries({ queryKey: trustRulesQuery(account.id).queryKey }),
  }));
</script>

<FormDialog
  bind:open={formOpen}
  look="window"
  title={win.connectTitle({ name: account.name })}
  action={ways.connect()}
  busy={connect.isPending}
  onsubmit={() => void fields?.submit()}
  onclose={() => {
    if (!made) onclose();
  }}
>
  <RuleFields bind:this={fields} onsubmit={(sent) => connect.mutate(sent)} />
  {#snippet notice()}{#if connect.isError}<ErrorState
        error={connect.error}
        title={win.connectFailed()}
      />{/if}{/snippet}
</FormDialog>

<FormDialog
  bind:open={useOpen}
  look="window"
  quiet
  other={null}
  title={made ? (rule ? ways.setUpNamed : win.connectedTitle)({ name: ruleName(made) }) : ""}
  action={win.done()}
  onsubmit={() => (useOpen = false)}
  {onclose}
>
  {#if made}
    {#if warning}
      <div class="k-callout k-callout--warn" role="status"><Icon name="warn" />{warning}</div>
    {/if}
    <RuleUse rule={made} servicePrincipal={account.id} />
    <div>
      <h3 class="k-label" id="{id}-a">{win.accepts()}</h3>
      <ul class="t-claims mono" aria-labelledby="{id}-a">
        {#each claimLines(made) as claim (claim)}<li>{claim}</li>{/each}
      </ul>
      {#if ownIssuer(made)}<p class="muted">{win.acceptsFrom({ issuer: made.issuer })}</p>{/if}
    </div>
  {/if}
</FormDialog>
