<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- No backup was made yet: how backups are set up on the host. The schedule's answer does not say when they never
     were; an empty list and the server's refusal do. -->
<script lang="ts">
  import * as r from "#lib/i18n/gen/backup-restore.ts";
  import BackupCommand from "./BackupCommand.svelte";
  import "./backups.css";
  import { SET_UP_COMMAND } from "./backups.ts";
</script>

<div class="stack">
  <p>{r.empty()}</p>
  <p class="muted">{r.setUp()}</p>
  <BackupCommand command={SET_UP_COMMAND} label={r.copySetUp()} />
</div>
