<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An error where a person works with SQL: also its error class and SQLSTATE, which no other page shows. -->
<script lang="ts">
  import type { ComponentProps } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  const props: Omit<ComponentProps<typeof ErrorState>, "detail"> = $props();
  const body = $derived(props.error instanceof ApiError ? props.error.body : undefined);
  const detail = $derived(
    !body?.class
      ? undefined
      : body.sqlstate
        ? m.errorClassSqlstate({ class: body.class, sqlstate: body.sqlstate })
        : m.errorClass({ class: body.class }),
  );
</script>

<ErrorState {...props} {detail} />
