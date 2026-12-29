<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A form of more than four fields, on a page of its own (up to four go into a FormDialog):

       <FormPage check={() => ((tried = true), valid)} {errors} error={general} {busy} onsubmit={save}
         action={m.create()} moreTitle={m.more()} moreSummary={summary} asideTitle={m.costTitle()}>
         <section class="k-panel">…fields…</section>
         {#snippet more()}…fields few people change…{/snippet}
         {#snippet aside()}…what it costs, what it will do…{/snippet}
         {#snippet cancel()}<a class="k-btn" href={…}>{m.cancel()}</a>{/snippet}
       </FormPage>

     The buttons stay in reach at the bottom of the window. "More options" is closed, its summary says what is set in
     it, and it opens by itself when a field in it has an error. The aside stands beside the fields from 1280 px and
     between them and the buttons below that, so a cost is read before the start. -->
<script lang="ts">
  import { tick, type Snippet } from "svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const id = $props.id();
  let {
    children,
    more,
    moreTitle,
    moreSummary,
    aside,
    asideTitle,
    notice,
    check,
    errors,
    error,
    busy,
    disabled = false,
    action,
    cancel,
    onsubmit,
  }: {
    /** The sections: `.k-panel`s. */
    children: Snippet;
    more?: Snippet;
    moreTitle?: string;
    /** What is set under More options, in one line. */
    moreSummary?: string;
    aside?: Snippet;
    asideTitle?: string;
    /** Something to read before saving again, as a `role="alert"`: it takes the focus after a save. */
    notice?: Snippet;
    /** Shows the fields' errors and says whether the form can be sent. */
    check: () => boolean;
    /** The errors the fields show now, by field: after a save the first of them takes the focus. */
    errors: Readonly<Partial<Record<string, string>>>;
    /** A refusal that belongs to no field. */
    error?: unknown;
    busy: boolean;
    /** The form cannot be sent at all; the page says why. */
    disabled?: boolean;
    /** The button's words, those of the work in progress while `busy`. */
    action: string;
    /** The Cancel link, the page's (it resolves its own route). */
    cancel: Snippet;
    /** The save: its promise ends with the answer, and a refusal comes back in `errors`, `error` or `notice`. */
    onsubmit: () => Promise<unknown>;
  } = $props();

  const general = $derived(error !== null && error !== undefined);
  let form = $state<HTMLFormElement>();
  let moreOpen = $state(false);
  let answered = $state(false);
  let sentFrom: (Element | null)[] = [];

  /** Moves the focus to the first field in error, else to the alert; false when there is neither. */
  async function toProblem(root: HTMLFormElement): Promise<boolean> {
    const target =
      root.querySelector<HTMLElement>("[aria-invalid=true]") ?? root.querySelector<HTMLElement>("[role=alert]");
    if (!target) return false;
    if (target.closest("details:not([open])")) {
      moreOpen = true;
      await tick(); // a field in a closed section cannot take the focus
    }
    if (!target.matches("input, select, textarea, button")) target.tabIndex = -1;
    target.focus();
    return true;
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    const root = e.currentTarget as HTMLFormElement;
    if (!check()) {
      await tick(); // the errors are drawn first
      await toProblem(root);
      return;
    }
    answered = false;
    // Where focus was when the save went: the button, or the field Enter was pressed in.
    sentFrom = [document.activeElement, e.submitter];
    await onsubmit().catch(() => undefined);
    answered = true;
  }

  // While a save is pending the fields and the button are disabled, so focus falls to the body, or stays where the
  // save was sent from when the answer comes before they are drawn disabled (`sentFrom`). The refusal reaches this
  // form a task after the save's promise ends, so this runs again when it does.
  $effect(() => {
    if (!answered || !form || !(general || notice || Object.values(errors).some(Boolean))) return;
    const root = form;
    void tick().then(async () => {
      const at = document.activeElement;
      // The person moved on: leave their focus, and do not move it on a later change.
      const moved = at && at !== document.body && !sentFrom.includes(at);
      if (moved || (await toProblem(root))) answered = false;
    });
  });
</script>

<form
  class="k-formpage {aside ? 'k-formpage--aside k-measure--side' : 'k-measure'}"
  novalidate
  onsubmit={submit}
  bind:this={form}
>
  {@render notice?.()}
  {#if general}<ErrorState {error} />{/if}
  <div class="k-formpage-cols">
    <!-- Disabled while a save is pending: a value typed then would be lost to the answer. -->
    <fieldset class="stack" disabled={busy}>
      {@render children()}
      {#if more}
        <details class="k-panel k-formpage-more" bind:open={moreOpen}>
          <summary class="k-panel-head">
            <h2>{moreTitle}</h2>
            {#if moreSummary}<span class="muted">{moreSummary}</span>{/if}
            <Icon name="cd" small />
          </summary>
          <div class="k-panel-body stack">{@render more()}</div>
        </details>
      {/if}
    </fieldset>
    {#if aside}
      <aside class="k-panel" aria-labelledby="{id}-aside">
        <div class="k-panel-head"><h2 id="{id}-aside">{asideTitle}</h2></div>
        <div class="k-panel-body">{@render aside()}</div>
      </aside>
    {/if}
  </div>
  <div class="k-formpage-actions row">
    {@render cancel()}
    <button class="k-btn k-btn--primary" disabled={busy || disabled}>{action}</button>
  </div>
</form>
