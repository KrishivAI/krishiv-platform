<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An error where a person works with SQL: also its error class and SQLSTATE, which no other page shows, and what to do. -->
<script lang="ts">
  import type { ComponentProps } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  const props: Omit<ComponentProps<typeof ErrorState>, "detail" | "hint"> = $props();
  const body = $derived(props.error instanceof ApiError ? props.error.body : undefined);
  const detail = $derived(
    !body?.class
      ? undefined
      : body.sqlstate
        ? m.errorClassSqlstate({ class: body.class, sqlstate: body.sqlstate })
        : m.errorClass({ class: body.class }),
  );

  // Loaded with the first error: the editor's first load does not carry it. Without it the error stands as it is.
  let errorHint = $state.raw<(typeof import("./hint.ts"))["errorHint"]>();
  $effect(() => {
    if (body?.class && !errorHint) {
      import("./hint.ts").then(
        (module) => (errorHint = module.errorHint),
        () => {},
      );
    }
  });
</script>

<ErrorState {...props} {detail} hint={errorHint?.(body?.class)} />
