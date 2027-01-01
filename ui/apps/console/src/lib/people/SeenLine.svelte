<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A person's line in a list: their email and when they were last here. A phone has room for the second only. -->
<script lang="ts">
  let { email, seen }: { email: string; seen: string } = $props();
</script>

<span class="mail">{`${email}, `}</span><span class="seen">{seen}</span>

<style>
  @media (max-width: 767px) {
    .mail {
      display: none;
    }
    .seen {
      display: inline-block;
    }
    .seen::first-letter {
      text-transform: uppercase;
    }
  }
</style>
