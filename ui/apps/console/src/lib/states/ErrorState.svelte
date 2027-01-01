<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Error: what happened, what to do, and the support id with a copy button; never a stack. The error class and
     SQLSTATE only where a person works with SQL (`sql/SqlError.svelte`). The console decides on `code` only (TA4.2);
     an unknown code by its HTTP status. A `412 conflict` is the "Changed since read" state. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { ApiError } from "#lib/api/client.ts";
  import { errorTitle, home } from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/states.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import SupportId from "./SupportId.svelte";

  let {
    error,
    onRetry,
    title,
    body,
    retryLabel,
    read = false,
    detail,
    details,
    heading = 3,
    hint,
  }: {
    error: unknown;
    onRetry?: (() => void) | undefined;
    title?: string;
    /** The text below `title` in place of the server's message, when the title already holds a part of it. */
    body?: string | undefined;
    /** What the button does, when it is not a retry. */
    retryLabel?: string;
    /** A page's or panel's own read (inside a workspace, or a list or settings read of /org and /me): a 404 there is
     * a route the server does not serve yet. */
    read?: boolean;
    /** One more line about the error, above its support id. */
    detail?: string | undefined;
    /** The name of a section, closed at first, that holds `detail` and the support id. */
    details?: string | undefined;
    /** 2 straight under the page's title. */
    heading?: 2 | 3;
    /** What to do, when the server's answer has no hint of its own. */
    hint?: string | undefined;
  } = $props();

  const api = $derived(error instanceof ApiError ? error : undefined);
  // A 404 on a page's or panel's own read: the server's router answers the same `not_found` for a route it does not
  // serve. Opt-in (`read`): a workspace page's reads, and the list and settings reads of /org and /me (a list is
  // never "not found"); an action error, a titled error, an /org detail read and /device keep the server's own words.
  const later = $derived(read && !title && api?.status === 404);
  const changed = $derived(api?.code === "conflict" && api.status === 412);
  const retryAfter = $derived(api?.retryAfterSeconds);

  function words(): string {
    if (title) return title;
    if (later) return m.laterTitle();
    if (changed) return m.changedTitle();
    switch (api?.code) {
      case "rate_limited":
        return m.rateLimitedTitle();
      case "unavailable":
        return m.unavailableTitle();
      default:
        return errorTitle();
    }
  }

  function text(): string | undefined {
    if (body !== undefined) return body;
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

{#snippet line()}{#if detail}<p class="cls">{detail}</p>{/if}{/snippet}
{#snippet id()}{#if api?.supportId}<SupportId id={api.supportId} />{/if}{/snippet}

<div class="k-error" role="alert">
  <Icon name="err" />
  <svelte:element this={`h${heading}`}>{words()}</svelte:element>
  {#if text()}<p>{text()}</p>{/if}
  {#if api?.body?.hint || hint}<p class="muted">{api?.body?.hint || hint}</p>{/if}
  {#if !details}{@render line()}{/if}
  {#if later}
    <div class="acts"><a class="k-btn" href={resolve("/")}>{home()}</a></div>
  {:else if onRetry}
    <div class="acts">
      <button class="k-btn" type="button" onclick={onRetry}>{retryLabel ?? (changed ? m.reload() : m.retry())}</button>
    </div>
  {:else if read}
    <div class="acts"><button class="k-btn" type="button" onclick={() => location.reload()}>{m.reload()}</button></div>
  {/if}
  {#if !details}
    {@render id()}
  {:else if detail || api?.supportId}
    <details>
      <summary>{details}</summary>
      {@render line()}
      {@render id()}
    </details>
  {/if}
</div>
