<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The identity providers of the sign-in settings (wireframe signin-settings.html):
     the list, Add and Edit in one dialog (issuer and client id stay as made: Edit shows them read-only), and in each
     row's menu Test with each check's outcome, and Turn off and Delete asking first. A `409 admins_would_lose_access`
     is said in the page's words; a `412` reads the provider again and keeps what was typed. The client secret is
     never here: the form takes its reference. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/signin.ts";
  import { keys } from "#lib/query.ts";
  import { isHttps, losesAdmins, type Provider, type ProviderCheck, providersQuery } from "./model.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";

  const list = createQuery(() => providersQuery());
  const client = useQueryClient();
  const id = $props.id();
  const refresh = () => client.invalidateQueries({ queryKey: keys.providers() });
  const reason = (e: unknown) => (e instanceof Error ? e.message : String(e));
  // A `412` of Turn off or Delete (sent on the version read when Confirm opened) is said in words, as Save's is.
  const said = (e: unknown, p?: Provider) =>
    losesAdmins(e)
      ? m.losesAdmins({ reason: reason(e) })
      : p && e instanceof ApiError && e.status === 412
        ? m.providerChanged({ name: p.name })
        : m.providerFailed({ reason: reason(e) });

  let done = $state("");
  let failed = $state("");
  let outcome = $state<{ name: string; checks: ProviderCheck[] }>();
  let status = $state<HTMLElement>();
  function clear() {
    done = "";
    failed = "";
    outcome = undefined;
  }
  async function say(text: string) {
    done = text;
    await tick(); // the button that had focus may be gone: focus goes to what it did
    status?.focus();
  }

  // Add (no `editing`) and Edit share one dialog.
  type Text = "name" | "issuer" | "client" | "secret";
  const EMPTY: Record<Text, string> = { name: "", issuer: "", client: "", secret: "" };
  let formOpen = $state(false);
  let editing = $state<Provider>();
  let text = $state({ ...EMPTY });
  let owns = $state(false);
  let problems = $state<Partial<Record<Text, string>>>({});
  let stale = $state(false);

  function openForm(p?: Provider) {
    clear();
    save.reset();
    stale = false;
    problems = {};
    editing = p;
    text = p
      ? {
          name: p.name,
          issuer: p.issuer,
          client: p.client_id,
          secret: p.client_secret_ref,
        }
      : { ...EMPTY };
    owns = p?.owns_email_domains ?? false;
    formOpen = true;
  }

  type Saved = { p: Provider | undefined; t: Record<Text, string>; owns: boolean };
  const save = createMutation(() => ({
    mutationFn: async ({ p, t, owns }: Saved) => {
      const shared = {
        name: t.name.trim(),
        client_secret_ref: t.secret.trim(),
        owns_email_domains: owns,
      };
      return body(
        p
          ? await api.PATCH("/api/v1/org/oidc-providers/{provider}", {
              params: { path: { provider: p.id }, header: ifMatch(p.version) },
              body: shared,
            })
          : await api.POST("/api/v1/org/oidc-providers", {
              body: { ...shared, issuer: t.issuer.trim(), client_id: t.client.trim() },
            }),
      );
    },
    onSuccess: async (made: Provider, { p }: Saved) => {
      formOpen = false;
      await say(p ? m.changed({ name: made.name }) : m.added({ name: made.name }));
    },
    onError: async (error: unknown, { p }: Saved) => {
      if (!p || !(error instanceof ApiError) || error.status !== 412) return;
      const now = (await list.refetch()).data?.find((x) => x.id === p.id);
      if (now) {
        editing = now;
        stale = true;
      }
    },
    onSettled: refresh,
  }));

  function submit() {
    stale = false;
    problems = {};
    for (const f of ["name", "issuer", "client", "secret"] as const)
      if (text[f].trim() === "") problems[f] = m.required();
    if (!problems.issuer && !editing && !isHttps(text.issuer.trim())) problems.issuer = m.issuerInvalid();
    if (Object.keys(problems).length === 0) save.mutate({ p: editing, t: { ...text }, owns });
  }

  const test = createMutation(() => ({
    mutationFn: async (p: Provider) =>
      body(await api.POST("/api/v1/org/oidc-providers/{provider}:test", { params: { path: { provider: p.id } } })),
    onMutate: clear,
    onSuccess: (answer: { checks: ProviderCheck[] }, p: Provider) => {
      outcome = { name: p.name, checks: answer.checks };
    },
    onError: (error: unknown, p: Provider) => {
      failed = m.testError({ name: p.name, reason: reason(error) });
    },
  }));
  const passed = $derived(
    outcome !== undefined && outcome.checks.length > 0 && outcome.checks.every((c) => c.outcome === "ok"),
  );
  const checkWord = (c: string) => (c === "discovery" ? m.checkDiscovery() : c === "key_set" ? m.checkKeySet() : c);

  const toggle = createMutation(() => ({
    mutationFn: async (p: Provider) =>
      body(
        await api.PATCH("/api/v1/org/oidc-providers/{provider}", {
          params: { path: { provider: p.id }, header: ifMatch(p.version) },
          body: { enabled: !p.enabled },
        }),
      ),
    onMutate: clear,
    onSuccess: (now: Provider) => say(now.enabled ? m.turnedOn({ name: now.name }) : m.turnedOff({ name: now.name })),
    onError: (error: unknown, p: Provider) => {
      failed = said(error, p);
    },
    onSettled: () => {
      asking = false;
      return refresh();
    },
  }));
  const remove = createMutation(() => ({
    mutationFn: async (p: Provider) => {
      await api.DELETE("/api/v1/org/oidc-providers/{provider}", {
        params: { path: { provider: p.id }, header: ifMatch(p.version) },
      });
    },
    onMutate: clear,
    onSuccess: (_: unknown, p: Provider) => say(m.deleted({ name: p.name })),
    onError: (error: unknown, p: Provider) => {
      failed = said(error, p);
    },
    onSettled: () => {
      asking = false;
      return refresh();
    },
  }));

  let asked = $state<{ provider: Provider; what: "off" | "delete" }>();
  let asking = $state(false);
  function ask(provider: Provider, what: "off" | "delete") {
    asked = { provider, what };
    asking = true;
  }
  const busy = $derived(test.isPending || toggle.isPending || remove.isPending);
</script>

{#snippet field(f: Text, label: string, help: string, fixed = false)}
  <Field {label} {help} error={problems[f]}>
    {#snippet control(at)}
      <input
        class="k-input"
        {...at}
        autocomplete="off"
        spellcheck="false"
        readonly={fixed || save.isPending}
        bind:value={text[f]}
      />
    {/snippet}
  </Field>
{/snippet}

{#snippet ownsField()}
  <div class="k-label-row">
    <label class="k-check">
      <input type="checkbox" bind:checked={owns} disabled={save.isPending} />{m.ownsDomains()}
    </label>
    <HelpTip topic={m.ownsDomains()} help={m.ownsDomainsHelp()} />
  </div>
{/snippet}

{#snippet notice()}
  {#if stale}
    <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{m.providerStale()}</div>
  {:else if save.isError}
    <div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{said(save.error)}</div>
  {/if}
{/snippet}

<section class="k-panel" aria-labelledby="{id}-p">
  <div class="k-panel-head">
    <h2 id="{id}-p">{m.providers()}</h2>
    <span class="spacer"></span>
    {#if list.isSuccess}
      <button class="k-btn k-btn--sm" type="button" onclick={() => openForm()}>{m.addProvider()}</button>
    {/if}
  </div>
  <div class="k-panel-body stack">
    {#if done}
      <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={status}>
        <Icon name="check" />{done}
      </div>
    {/if}
    {#if failed}<div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{failed}</div>{/if}
    {#if outcome}
      <div class="k-callout {passed ? 'k-callout--plain' : 'k-callout--warn'}" role="status">
        <Icon name={passed ? "check" : "warn"} />
        <div>
          <p>{passed ? m.testPassed({ name: outcome.name }) : m.testFailed({ name: outcome.name })}</p>
          <ul class="si-checks">
            {#each outcome.checks as c, i (i)}
              <li>
                {m.testCheck({ check: checkWord(c.check), outcome: c.outcome === "ok" ? m.checkOk() : c.outcome })}
              </li>
            {/each}
          </ul>
        </div>
      </div>
    {/if}

    {#if list.isPending}
      <Loading lines={2} />
    {:else if list.isError}
      <ErrorState error={list.error} onRetry={() => list.refetch()} />
    {:else if list.data.length === 0}
      <p class="muted">{m.noProviders()}</p>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.providersLabel()}>
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th>{m.colProvider()}</th>
              <th>{m.colState()}</th>
              <th>{m.colDomains()}</th>
              <th><span class="sr-only">{m.colActions()}</span></th>
            </tr>
          </thead>
          <tbody>
            {#each list.data as p (p.id)}
              <tr>
                <td class="lead" data-label={m.colProvider()}>
                  <span class="si-who"><span>{p.name}</span><span class="muted">{p.issuer}</span></span>
                </td>
                <td data-label={m.colState()}>
                  <span class="k-badge" class:k-badge--ok={p.enabled}>{p.enabled ? m.on() : m.off()}</span>
                </td>
                <td data-label={m.colDomains()}>{p.owns_email_domains ? m.owned() : m.notOwned()}</td>
                <td data-label={m.colActions()}>
                  <MoreMenu name={p.name}>
                    {#snippet items(close)}
                      <button
                        type="button"
                        role="menuitem"
                        disabled={busy}
                        onclick={() => {
                          close();
                          test.mutate(p);
                        }}
                      >
                        {m.test()}
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        disabled={busy}
                        onclick={() => {
                          close();
                          openForm(p);
                        }}
                      >
                        {m.edit()}
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        disabled={busy}
                        onclick={() => {
                          close();
                          if (p.enabled) ask(p, "off");
                          else toggle.mutate(p);
                        }}
                      >
                        {p.enabled ? m.turnOff() : m.turnOn()}
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        class="danger"
                        disabled={busy}
                        onclick={() => {
                          close();
                          ask(p, "delete");
                        }}
                      >
                        {m.remove()}
                      </button>
                    {/snippet}
                  </MoreMenu>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </div>
</section>

<FormDialog
  bind:open={formOpen}
  title={editing ? m.editTitle({ name: editing.name }) : m.addProvider()}
  action={save.isPending ? m.saving() : m.save()}
  busy={save.isPending}
  locked={save.isPending}
  onsubmit={submit}
  notice={stale || save.isError ? notice : undefined}
>
  {@render field("name", m.name(), m.nameHelp())}
  {#if editing}
    {@render field("issuer", m.issuer(), m.issuerHelp(), true)}
    {@render field("client", m.clientId(), m.clientIdHelp(), true)}
    {@render field("secret", m.secretRef(), m.secretRefHelp())}
    {@render ownsField()}
  {:else}
    {@render field("issuer", m.issuer(), m.issuerHelp())}
    {@render field("client", m.clientId(), m.clientIdHelp())}
    {@render field("secret", m.secretRef(), m.secretRefHelp())}
    <details>
      <summary>{m.moreOptions()}</summary>
      {@render ownsField()}
    </details>
  {/if}
</FormDialog>

{#if asked}
  {@const { provider, what } = asked}
  <Confirm
    bind:open={asking}
    title={what === "off" ? m.offTitle({ name: provider.name }) : m.deleteTitle({ name: provider.name })}
    action={what === "off" ? m.turnOff() : m.remove()}
    danger
    busy={toggle.isPending || remove.isPending}
    onconfirm={() => (what === "off" ? toggle.mutate(provider) : remove.mutate(provider))}
  >
    <p>{what === "off" ? m.offBody({ name: provider.name }) : m.deleteBody({ name: provider.name })}</p>
  </Confirm>
{/if}
