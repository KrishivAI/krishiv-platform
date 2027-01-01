<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Asks before a change to a job that is not saved is lost, and then makes the move that waited. The browser's Back
     and Forward stay moves in its history: a new entry would lead the next Back into the form again. -->
<script lang="ts">
  import { goto, type BeforeNavigate } from "$app/navigation";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/jobs-leave.ts";

  let {
    open = $bindable(),
    leaving,
    onleave,
  }: {
    open: boolean;
    /** None: `onleave` leaves by itself. */
    leaving?: BeforeNavigate | undefined;
    /** Before the move, so that the form lets it through. */
    onleave: () => void;
  } = $props();

  function leave() {
    onleave();
    open = false;
    if (leaving?.type === "popstate") history.go(leaving.delta);
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the move the person started, let through
    else if (leaving?.to) void goto(leaving.to.url);
  }
</script>

<Confirm bind:open title={m.title()} action={m.leave()} dismiss={m.stay()} danger onconfirm={leave}>
  <p>{m.body()}</p>
</Confirm>
