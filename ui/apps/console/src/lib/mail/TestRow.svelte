<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A test of the saved mail server, to the caller's own address. "Sent" means that the mail server took it, so the row
     says to look in the inbox. What the server answered holds for the settings it was sent with: the page makes this
     row anew with each version. -->
<script lang="ts">
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import * as m from "#lib/i18n/gen/mail.ts";
  import { momentText } from "#lib/moment.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import type { EmailResult } from "./query.ts";
  import { mayArrive, reasonOf } from "./reason.ts";
  import "#lib/health/system.css";

  let {
    changed,
    ongone,
  }: {
    /** The form has changes that are not saved, which a test would not use. */
    changed: boolean;
    /** The server says that none is set: the one shown was removed elsewhere. */
    ongone: () => void;
  } = $props();

  const me = createQuery(meQuery);
  const email = $derived(me.data?.email ?? "");
  const key = retryKey();
  let result = $state.raw<{ is: EmailResult; id: string | null; at: string }>();
  let box = $state<HTMLElement>();

  const test = createMutation(() => ({
    mutationFn: async () => {
      const answer = await api.POST("/api/v1/org/mail:test", { params: { header: key.headers("test") } });
      return { is: body(answer), id: answer.response.headers.get("x-request-id") };
    },
    onSuccess: (now: { is: EmailResult; id: string | null }) => {
      key.done();
      result = { ...now, at: new Date().toISOString() };
    },
    onError: (error: unknown) => {
      result = undefined;
      if (error instanceof ApiError && error.status === 404) ongone();
    },
    onSettled: async () => {
      await tick(); // the button was disabled: the focus goes to the answer, unless the person went on to a field
      const at = document.activeElement;
      if (!at || at === document.body || box?.contains(at)) box?.focus();
    },
  }));
  const failed = $derived(result?.is.outcome === "failed" ? result : undefined);
  const why = $derived(reasonOf(failed?.is.reason));
  const late = $derived(mayArrive(failed?.is.reason));
  const line = $derived.by(() => {
    if (changed) return m.testUnsaved();
    return result?.is.outcome === "sent"
      ? m.testTakenLine({ email, when: momentText(result.at, Date.now()) })
      : m.testLine({ email });
  });
</script>

{#snippet send()}
  <button type="button" class="k-btn" disabled={test.isPending || changed} onclick={() => test.mutate()}>
    {test.isPending ? m.testing() : result?.is.outcome === "sent" ? m.testAgain() : m.test()}
  </button>
{/snippet}

<div class="ml-test" role="status" tabindex="-1" bind:this={box}>
  {#if test.isError}<ErrorState error={test.error} title={m.testFailed()} heading={2} />{/if}
  {#if failed}
    <section class={["k-error", late && "sy-warn"]}>
      <Icon name={late ? "warn" : "err"} />
      <h2>{why.what}</h2>
      <p>{late ? why.todo : m.notSent({ what: why.todo })}</p>
      <div class="acts">{@render send()}</div>
      <details class="sy-support">
        <summary>{m.forSupport()}</summary>
        <!-- Not translated: it is read out to the support. -->
        <dl>
          {#if failed.id}<div>
              <dt>request</dt>
              <dd>{failed.id}</dd>
            </div>{/if}
          <div>
            <dt>time</dt>
            <dd>{failed.at}</dd>
          </div>
          <div>
            <dt>reason</dt>
            <dd>{failed.is.reason ?? "-"}</dd>
          </div>
          {#if failed.is.smtp_code !== undefined}<div>
              <dt>SMTP</dt>
              <dd>{failed.is.smtp_code}</dd>
            </div>{/if}
        </dl>
      </details>
    </section>
  {:else}
    <ul class="k-list k-list--facts">
      <ListRow
        icon={result?.is.outcome === "sent" ? "check" : "mail"}
        name={result?.is.outcome === "sent" ? m.testTaken() : m.testName()}
        {line}
        end={send}
      />
    </ul>
  {/if}
</div>
