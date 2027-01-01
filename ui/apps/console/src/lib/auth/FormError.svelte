<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A failed sign-in call: what happened and what to do (errors.ts), and the support id when it is not the person's own
     mistake. Announced as an alert. `invalid` is the page's words for a `400` that names no field, `taken` the ones for
     a `409`. -->
<script lang="ts">
  import SupportId from "#lib/states/SupportId.svelte";
  import AuthNotice from "./AuthNotice.svelte";
  import { signInProblem, supportIdOf, type Credential, type Problem } from "./errors";

  let {
    error,
    credential = "password",
    invalid,
    taken,
  }: {
    error: unknown;
    credential?: Credential;
    invalid?: Problem | undefined;
    taken?: Problem | undefined;
  } = $props();
  const supportId = $derived(supportIdOf(error));
  const problem = $derived(signInProblem(error, credential, invalid, taken));
</script>

<AuthNotice title={problem.title} line={problem.line}>
  {#if supportId}<SupportId id={supportId} />{/if}
</AuthNotice>
