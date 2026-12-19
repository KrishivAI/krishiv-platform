<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The notebook's Python kernel: its state next to the toolbar,
     Interrupt, Restart and Stop kernel while it runs, the five start stages with their times while it starts, a
     stopped kernel's reason with "Start kernel" or "Restart kernel", the reconnect note while the socket is down, and
     when the kernel stops on its own (idle, with "Keep running"; its lifetime).
     Outputs and the file always stay. -->
<script lang="ts">
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import type { PythonKernel, Stage } from "#lib/notebooks/pykernel.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let { kernel, disabled = false }: { kernel: PythonKernel; disabled?: boolean } = $props();

  const k = $derived(kernel.kernel);
  const conn = $derived(kernel.connection);
  let stopping = $state(false);
  let stopError = $state<unknown>();

  const label = $derived.by(() => {
    if (!k) return m.kernelNone();
    if (k.state === "starting") return m.kernelStarting();
    if (k.state === "restarting") return m.kernelRestarting();
    if (k.state === "stopped") return m.kernelStopped();
    return kernel.busy ? m.kernelBusy() : m.kernelReady();
  });
  const dot = $derived(
    !k || k.state === "stopped" ? "" : k.state === "ready" && !kernel.busy ? "k-dot--ok" : "k-dot--warn",
  );

  let now = $state(Date.now());
  /** The stop that is near: the server names one from 10 min before an idle stop and an hour before the lifetime ends. */
  const nearStop = $derived.by(() => {
    if (k?.state !== "ready" || !k.stops_at || !k.stop_reason) return undefined;
    if (k.stop_reason === "idle" && kernel.busy) return undefined;
    const min = Math.max(1, Math.ceil((Date.parse(k.stops_at) - now) / 60_000));
    return { reason: k.stop_reason, time: min >= 60 ? m.stopsInHour() : m.stopsInMinutes({ n: min }) };
  });
  $effect(() => {
    if (!k?.stops_at) return;
    now = Date.now();
    const timer = setInterval(() => (now = Date.now()), 10_000);
    return () => clearInterval(timer);
  });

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

  async function stop(): Promise<void> {
    stopping = true;
    stopError = undefined;
    try {
      await kernel.stop();
    } catch (e) {
      stopError = e;
    } finally {
      stopping = false;
    }
  }
</script>

<div class="nb-kernel">
  <span class="nb-kernel-state" role="status" aria-live="polite">
    <span class="k-dot {dot}" aria-hidden="true"></span>{label}
  </span>
  <!-- Said once: the minutes beside it count down without being read out. -->
  <span class="sr-only" role="status">
    {#if nearStop}{nearStop.reason === "idle" ? m.stopsSoonIdle() : m.stopsSoonLifetime()}{/if}
  </span>
  {#if nearStop}
    <span class="nb-kernel-stops">
      <Icon name="warn" small />
      {nearStop.reason === "idle" ? m.stopsIdle({ time: nearStop.time }) : m.stopsLifetime({ time: nearStop.time })}
      {#if nearStop.reason === "idle"}
        <button type="button" class="k-btn k-btn--sm" disabled={!kernel.ready} onclick={() => kernel.keepRunning()}>
          {m.keepRunning()}
        </button>
      {/if}
    </span>
  {/if}
  {#if k && (k.state === "ready" || k.state === "restarting")}
    <span class="nb-kernel-tools">
      <button
        type="button"
        class="k-btn k-btn--sm"
        disabled={disabled || !kernel.interruptible}
        onclick={() => kernel.interrupt()}
      >
        {m.interrupt()}
      </button>
      <button
        type="button"
        class="k-btn k-btn--sm"
        disabled={disabled || !kernel.ready}
        onclick={() => kernel.restart()}
      >
        {m.restart()}
      </button>
      <button type="button" class="k-btn k-btn--sm" disabled={disabled || stopping} onclick={() => void stop()}>
        {m.stopKernel()}
      </button>
    </span>
  {/if}
</div>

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
  <ErrorState plain title={m.stopFailed()} error={stopError} onRetry={() => void stop()} />
{/if}
{#if kernel.startError !== undefined}
  <ErrorState plain title={m.startFailed()} error={kernel.startError} onRetry={() => void kernel.ensure()} />
{:else if k?.state === "stopped"}
  <div class="k-callout nb-note" role="note">
    <Icon name="info" />
    <div>
      <p>{k.outputs_lost ? `${stoppedText} ${m.stoppedOutputsLost()}` : stoppedText}</p>
      <p>
        <button type="button" class="k-btn k-btn--sm" {disabled} onclick={() => void kernel.ensure()}>
          {k.reason === "user" || k.reason === "idle" ? m.startKernel() : m.restartKernel()}
        </button>
      </p>
    </div>
  </div>
{:else if conn.kind === "refused"}
  <ErrorState plain title={m.connectionRefused()} error={conn.why} onRetry={() => kernel.reconnect()} />
{:else if conn.kind === "reconnecting"}
  <div class="k-callout k-callout--warn nb-note" role="status">
    <Icon name="warn" />
    <div>
      <p>{m.reconnecting()}</p>
      <p>
        <button type="button" class="k-btn k-btn--sm" onclick={() => kernel.reconnect()}>{m.reconnectNow()}</button>
      </p>
    </div>
  </div>
{/if}
