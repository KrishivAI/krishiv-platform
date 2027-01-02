<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Why "Back up now" did not start a backup. -->
<script lang="ts">
  import { ApiError } from "#lib/api/client.ts";
  import * as b from "#lib/i18n/gen/backups.ts";
  import BackupRefusal from "./BackupRefusal.svelte";

  let { error }: { error: unknown } = $props();
  const refused = $derived(error instanceof ApiError ? error : undefined);
  const plain = $derived(
    refused?.errorClass === "backup_running" ? b.nowRunning() : refused?.status === 403 ? b.refused() : undefined,
  );
  const reason = $derived(error instanceof Error ? error.message : String(error));
  const hint = $derived(plain ? undefined : refused?.body?.hint);
</script>

<BackupRefusal text={plain ?? b.nowFailed({ reason })} {...hint && { hint }} />
