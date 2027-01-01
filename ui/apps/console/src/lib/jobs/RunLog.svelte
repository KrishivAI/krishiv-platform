<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One attempt's log: read from its start and followed while the attempt runs. The page mounts one for each attempt. -->
<script lang="ts">
  import { untrack } from "svelte";
  import * as m from "#lib/i18n/gen/jobs-run.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { followLog, KEPT, withLines, type LogEntry, type LogOf } from "./log.ts";

  type Props = { of: LogOf };
  let { of }: Props = $props();

  let lines = $state.raw<LogEntry[]>([]);
  let phase = $state<"reading" | "live" | "lost" | "ended">("reading");
  let begun = $state(false);
  let error = $state.raw<unknown>();
  let round = $state(0);
  let trimmed = $state(false);

  async function follow(signal: AbortSignal) {
    let kept: LogEntry[] = [];
    try {
      for await (const news of followLog(of, signal)) {
        if (signal.aborted) return;
        if ("lines" in news) {
          const all = kept.length + news.lines.length;
          kept = withLines(kept, news.lines);
          if (all > KEPT && kept.length === KEPT) trimmed = true;
          lines = kept;
          begun = true;
        } else if ("ended" in news) phase = "ended";
        else phase = news.connected ? "live" : "lost";
      }
    } catch (e) {
      if (!signal.aborted) error = e;
    }
  }
  $effect(() => {
    void round;
    const stop = new AbortController();
    // A read of the run gives a new object for the same attempt: that must not start the log again.
    untrack(() => void follow(stop.signal));
    return () => stop.abort();
  });
  function retry() {
    error = undefined;
    trimmed = false;
    phase = "reading";
    round += 1;
  }

  // The box stays at its end while the reader is there; away from it, new lines do not move what is read.
  let box: HTMLElement | undefined = $state();
  let atEnd = $state(true);
  const toEnd = () => {
    if (box) box.scrollTop = box.scrollHeight;
  };
  function scrolled() {
    if (box) atEnd = box.scrollHeight - box.scrollTop - box.clientHeight < 24;
  }
  $effect(() => {
    if (lines.length > 0 && atEnd) toEnd();
  });

  const clock = $derived(
    new Intl.DateTimeFormat(locale(), {
      timeZone: timeZone(),
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
      hourCycle: "h23",
    }),
  );
  function at(iso: string | undefined): string {
    const ms = Date.parse(iso ?? "");
    return Number.isNaN(ms) ? "" : clock.format(ms);
  }

  let copied = $state(false);
  let copyFailed = $state(false);
  const plain = (l: LogEntry) =>
    [[l.time, l.level.toUpperCase(), l.text, l.errorClass && `[${l.errorClass}]`].filter(Boolean).join(" "), l.sql]
      .filter(Boolean)
      .join("\n");
  async function copy() {
    copyFailed = false;
    try {
      await navigator.clipboard.writeText(lines.map(plain).join("\n"));
      copied = true;
      setTimeout(() => (copied = false), 2000);
    } catch {
      copyFailed = true;
    }
  }
  const title = $derived(m.logTitle({ task: of.task }));
</script>

<section class="jb-log">
  <header>
    <h3>{title}</h3>
    <span class="jb-quiet">
      {of.pass > 0 ? m.logAttemptPass({ n: of.attempt, pass: of.pass }) : m.logAttempt({ n: of.attempt })}
    </span>
    {#if phase === "live" && !error}<span class="k-badge k-badge--info">{m.logLive()}</span>{/if}
    <span class="jb-log-tools">
      {#if !atEnd && lines.length > 0}
        <button type="button" class="k-btn k-btn--sm" onclick={toEnd}>{m.logNewest()}</button>
      {/if}
      {#if lines.length > 0}
        <button type="button" class="k-btn k-btn--sm" onclick={copy}>
          <Icon name={copied ? "check" : "copy"} small />{m.logCopy()}
        </button>
      {/if}
    </span>
    <span class="sr-only" role="status">{copied ? m.logCopied() : ""}</span>
  </header>
  {#if copyFailed}<p class="jb-quiet" role="alert">{m.logCopyFailed()}</p>{/if}
  {#if phase === "lost" && !error}<p class="jb-quiet" role="status">{m.logReconnecting()}</p>{/if}
  {#if trimmed}<p class="jb-quiet">{m.logTrimmed({ count: KEPT })}</p>{/if}
  {#if error}<ErrorState read {error} onRetry={retry} />{/if}
  {#if lines.length > 0}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="jb-log-box" tabindex="0" role="region" aria-label={title} bind:this={box} onscroll={scrolled}>
      <ol>
        {#each lines as l (l.offset)}
          <li class:jb-log-err={l.level === "error"}>
            {#if at(l.time)}<time datetime={l.time}>{at(l.time)}</time>{/if}
            <span class="jb-log-level">{l.level === "error" ? m.logError() : m.logInfo()}</span>
            <span class="jb-log-text">
              {l.errorClass ? `${l.text} ` : l.text}{#if l.errorClass}<code>[{l.errorClass}]</code>{/if}
              {#if l.sql}<code class="jb-log-sql">{l.sql}</code>{/if}
            </span>
          </li>
        {/each}
      </ol>
    </div>
  {:else if !error}
    {#if begun}
      <p class="jb-quiet">{phase === "ended" ? m.logEmptyEnded() : m.logEmpty()}</p>
    {:else}
      <Loading lines={4} />
    {/if}
  {/if}
</section>
