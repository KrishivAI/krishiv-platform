<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An error where a person works with SQL: an engine's reason is the title, then the line, what may be meant or what
     to do. Its error class, SQLSTATE and support id are for whoever is asked for help, behind "Details for support". -->
<script lang="ts">
  import type { ComponentProps } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  const {
    line,
    what,
    ...props
  }: Omit<ComponentProps<typeof ErrorState>, "detail" | "details" | "hint" | "title" | "body"> & {
    /** The line of the statement the engine names. */
    line?: number | undefined;
    /** What failed, as the title, when it is not the statement: the engine's reason goes below it. */
    what?: string | undefined;
  } = $props();
  const body = $derived(props.error instanceof ApiError ? props.error.body : undefined);
  const detail = $derived(
    !body?.class
      ? undefined
      : body.sqlstate
        ? m.errorClassSqlstate({ class: body.class, sqlstate: body.sqlstate })
        : m.errorClass({ class: body.class }),
  );
  // An engine's class is in capitals. The platform's own refusals ("conflict") and the codes that say when to try
  // again have their words in ErrorState.
  const engine = $derived(
    /^[A-Z]/.test(body?.class ?? "") && body?.code !== "rate_limited" && body?.code !== "unavailable",
  );

  // Loaded with the first error: the editor's first load does not carry it. The error waits for it, so that its title
  // is read once; when it cannot be loaded, the error stands as the server sent it.
  let words = $state.raw<typeof import("./failure-words.ts") | "none">();
  $effect(() => {
    if (body && !words) {
      import("./failure-words.ts").then(
        (module) => (words = module),
        () => (words = "none"),
      );
    }
  });
  const reason = $derived(
    engine && body && words && words !== "none" ? words.reasonOf(body, line !== undefined, locale()) : undefined,
  );
  const details = $derived(words && words !== "none" ? words.support() : undefined);
  const text = $derived(
    words &&
      words !== "none" &&
      [
        line !== undefined && words.failedLine({ line }),
        what && reason && reason.title + (/[.?!]$/.test(reason.title) ? "" : "."),
        reason?.text,
      ]
        .filter(Boolean)
        .join(" "),
  );
</script>

{#if reason}
  <ErrorState {...props} {detail} {details} title={what ?? reason.title} body={text || ""} hint={reason.hint} />
{:else if !body || words}
  <ErrorState {...props} {detail} {details} {...what ? { title: what } : {}} />
{/if}
