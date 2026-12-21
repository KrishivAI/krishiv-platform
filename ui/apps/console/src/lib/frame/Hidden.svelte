<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An area the person cannot see: "not found", outside any frame (X8), so the answer tells nothing about what is
     there. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import * as m from "#lib/i18n/gen/frame.ts";
  import * as st from "#lib/i18n/gen/states.ts";
</script>

<svelte:head><title>{st.notFoundTitle()} · {m.productName()}</title></svelte:head>

<main class="k-page" id="main">
  <h1>{st.notFoundTitle()}</h1>
  <p>{st.notFoundBody()}</p>
  <a class="k-btn" href={resolve("/")}>{m.home()}</a>
</main>
