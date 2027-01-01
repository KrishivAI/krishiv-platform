<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What there is to say about the notebook's Python: the five stages while it starts, why it stopped with the button
     that starts it, a start or stop that failed, and the lost connection. Nothing while it runs. Outputs and the file
     always stay. -->
<script lang="ts">
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import type { PythonKernel, Stage } from "#lib/notebooks/pykernel.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let { kernel }: { kernel: PythonKernel } = $props();

  const k = $derived(kernel.kernel);
  const conn = $derived(kernel.connection);
  let stopError = $state<unknown>();

  const stageName: Record<Stage, () => string> = {
    queued: m.stageQueued,
    sandbox: m.stageSandbox,
    environment: m.stageEnvironment,
    kernel: m.stageKernel,
    session: m.stageSession,
  };

  const stoppedText = $derived.by(() => {
    switch (k?.reason) {
      case "user":
        return m.stoppedUser();
      case "idle":
        return m.stoppedIdle();
      case "lifetime":
        return m.stoppedLifetime();
      case "admin":
        return m.stoppedAdmin();
      default:
        return m.stoppedCrash();
    }
  });

  /** "Stop Python" of the page's menu. */
  export async function stop(): Promise<void> {
    stopError = undefined;
    try {
      await kernel.stop();
    } catch (e) {
      stopError = e;
    }
  }
</script>

<!-- Always there, so that a start is announced; without words it takes no room. -->
<p class={["nb-quiet nb-kernel", k?.state !== "starting" && k?.state !== "restarting" && "sr-only"]} role="status">
  {#if k?.state === "starting"}{m.kernelStarting()}{:else if k?.state === "restarting"}{m.kernelRestarting()}{/if}
</p>
{#if k?.state === "starting" && kernel.stages.length > 0}
  <div class="nb-stages" role="group" aria-label={m.kernelStages()}>
    <ol>
      {#each kernel.stages as s (s.stage)}
        <li class="nb-stage is-{s.state}">
          {#if s.state === "done"}
            <Icon name="check" small />
          {:else if s.state === "current"}
            <span class="k-spin" aria-hidden="true"></span>
          {/if}
          <span>{stageName[s.stage]()}</span>
          {#if s.ms !== undefined}<span class="nb-quiet">{durationText(s.ms, locale())}</span>{/if}
        </li>
      {/each}
    </ol>
    <p class="nb-quiet">{m.memoryNote()}</p>
  </div>
{/if}

{#if stopError !== undefined && k?.state !== "stopped"}
  <ErrorState title={m.stopFailed()} error={stopError} onRetry={() => void stop()} />
{/if}
{#if kernel.startError !== undefined}
  <ErrorState title={m.startFailed()} error={kernel.startError} onRetry={() => void kernel.ensure()} />
{:else if k?.state === "stopped"}
  <div class="nb-note" role="note">
    <p>{k.outputs_lost ? `${stoppedText} ${m.stoppedOutputsLost()}` : stoppedText}</p>
    <p>
      <button type="button" class="k-btn k-btn--sm" onclick={() => void kernel.ensure()}>
        {k.reason === "user" || k.reason === "idle" ? m.startKernel() : m.restartKernel()}
      </button>
    </p>
  </div>
{:else if conn.kind === "reconnecting"}
  <div class="nb-note nb-note--warn" role="status">
    <Icon name="warn" />
    <div>
      <p>{m.reconnecting()}</p>
      <p>
        <button type="button" class="k-btn k-btn--sm" onclick={() => kernel.reconnect()}>{m.reconnectNow()}</button>
      </p>
    </div>
  </div>
{/if}
