<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Error: what happened, what to do, and the support id with a copy button; never a stack. The error class and
     SQLSTATE only where a person works with SQL (`code`). The console decides on `code` only (TA4.2); an unknown code by its
     HTTP status. A `412 conflict` is the "Changed since read" state. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { ApiError } from "#lib/api/client.ts";
  import { home } from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/states.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import SupportId from "./SupportId.svelte";

  let {
    error,
    onRetry,
    title,
    retryLabel,
    code = false,
    read = false,
  }: {
    error: unknown;
    onRetry?: () => void;
    title?: string;
    /** What the button does, when it is not a retry. */
    retryLabel?: string;
    /** The SQL editor's errors: also the error class and SQLSTATE. */
    code?: boolean;
    /** A page's or panel's own read (inside a workspace, or a list or settings read of /org and /me): a 404 there is
     * a route the server does not serve yet. */
    read?: boolean;
  } = $props();

  const api = $derived(error instanceof ApiError ? error : undefined);
  // A 404 on a page's or panel's own read: the server's router answers the same `not_found` for a route it does not
  // serve. Opt-in (`read`): a workspace page's reads, and the list and settings reads of /org and /me (a list is
  // never "not found"); an action error, a titled error, an /org detail read and /device keep the server's own words.
  const later = $derived(read && !title && api?.status === 404);
  const changed = $derived(api?.code === "conflict" && api.status === 412);
  const retryAfter = $derived(api?.retryAfterSeconds);

  function heading(): string {
    if (title) return title;
    if (later) return m.laterTitle();
    if (changed) return m.changedTitle();
    switch (api?.code) {
      case "rate_limited":
        return m.rateLimitedTitle();
      case "unavailable":
        return m.unavailableTitle();
      default:
        return m.errorTitle();
    }
  }

  function text(): string | undefined {
    if (later) return m.laterBody();
    if (changed) return m.changedBody();
    if (api?.code === "rate_limited" && retryAfter !== undefined) {
      return retryAfter < 120
        ? m.rateLimitedBody({ seconds: retryAfter })
        : m.rateLimitedMinutes({ minutes: Math.ceil(retryAfter / 60) });
    }
    // `fetch` rejects with a TypeError when no answer came; any other error that is not the server's has no words here.
    if (error instanceof TypeError) return read ? m.offlineRead() : m.offline();
    return api?.body?.message;
  }
</script>

<div class="k-error" role="alert">
  <h3><Icon name="err" />{heading()}</h3>
  {#if text()}<p>{text()}</p>{/if}
  {#if api?.body?.hint}<p class="muted">{api.body.hint}</p>{/if}
  {#if code && api?.body?.class}
    <p class="cls">
      {api.body.sqlstate
        ? m.errorClassSqlstate({ class: api.body.class, sqlstate: api.body.sqlstate })
        : m.errorClass({ class: api.body.class })}
    </p>
  {/if}
  {#if api?.supportId}<SupportId id={api.supportId} />{/if}
  {#if later}
    <div><a class="k-btn" href={resolve("/")}>{home()}</a></div>
  {:else if onRetry}
    <div>
      <button class="k-btn" type="button" onclick={onRetry}>{retryLabel ?? (changed ? m.reload() : m.retry())}</button>
    </div>
  {:else if read}
    <div><button class="k-btn" type="button" onclick={() => location.reload()}>{m.reload()}</button></div>
  {/if}
</div>
