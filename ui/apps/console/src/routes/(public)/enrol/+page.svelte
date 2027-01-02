<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The forced second step, `/enrol`: a restricted session (a password sign-in with no second
     step, inside the enrolment window) gets `403 second_factor_required` on every full route, and the root layout
     sends it here with `next`. Enrol adds a passkey or a one-time code (`me/credentials/…:begin|finish`, which a
     restricted session may call); the session becomes full and the page goes to `next` (nav.ts safeNext) or `/`.
     Under `passkey_only` (no password in `auth/methods`) only the passkey routes are open (rule 3), so only a passkey
     is offered. A session that ended meanwhile goes back to sign in. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- `next` is a checked path of this origin (safeNext) */
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import AuthCard from "#lib/auth/AuthCard.svelte";
  import Enrol from "#lib/auth/Enrol.svelte";
  import * as auth from "#lib/i18n/gen/auth.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { openPath, safeNext, sessionEndedHref } from "#lib/nav.ts";
  import { tellTabs } from "#lib/person.ts";
  import { keys } from "#lib/query.ts";
  import Loading from "#lib/states/Loading.svelte";

  const queryClient = useQueryClient();
  const next = $derived(safeNext(page.url.searchParams.get("next"), location.origin));
  const methods = createQuery(() => ({
    queryKey: keys.authMethods(),
    queryFn: async () => body(await api.GET("/api/v1/auth/methods")),
  }));

  // The identity provider may have led here: a restricted session began, and the other tabs have it too.
  tellTabs(null);

  async function done() {
    queryClient.clear(); // the restricted session's answers are not kept
    tellTabs(null);
    await openPath(next ?? resolve("/"), (path) => goto(path, { replaceState: true }));
  }
</script>

<svelte:head><title>{auth.enrolTitle()} · {frame.productName()}</title></svelte:head>
<AuthCard>
  {#if methods.isPending}
    <Loading stage={auth.enrolTitle()} />
  {:else}
    <!-- Without the methods (an error) both choices show; the server refuses what the install does not allow. -->
    <Enrol
      kind={methods.data?.password === false ? "passkey" : undefined}
      app={methods.data?.authenticator_app !== false}
      onDone={() => void done()}
      onSessionEnded={() =>
        void goto(sessionEndedHref(next ?? "/", methods.data?.password !== false), { replaceState: true })}
    />
  {/if}
</AuthCard>
