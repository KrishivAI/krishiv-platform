<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A section beside the page: its heading, its content and the border that a person drags, moves with the arrow keys
     or double-clicks to put back. Dragged nearly shut it closes. The frame loads this with the first page that has
     one (`sections.svelte.ts`). -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/sections.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { layout } from "./section-layout.svelte.ts";
  import { MIN, STEP } from "./section-size.ts";
  import type { SectionOf, Side } from "./sections.svelte.ts";

  let { side, of, app }: { side: Side; of: SectionOf; app: HTMLElement | undefined } = $props();

  // The window may have changed on a page without a section, where nobody listens.
  $effect.pre(() => {
    layout.window = innerWidth;
  });
  const width = $derived(layout.width[side]);
  const property = $derived(side === "left" ? "--l" : "--r");
  // Through the CSSOM: the policy of the page allows no inline style.
  $effect.pre(() => {
    const [to, name] = [app, property];
    to?.style.setProperty(name, `${width}px`);
    return () => to?.style.removeProperty(name);
  });

  let from: { x: number; width: number } | undefined = $state();
  const outward = $derived(side === "left" ? 1 : -1);
  function down(e: PointerEvent & { currentTarget: HTMLElement }) {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    from = { x: e.clientX, width };
  }
  function move(e: PointerEvent) {
    if (from) layout.resize(side, from.width + (e.clientX - from.x) * outward, false);
  }
  function up() {
    if (!from) return;
    // Dragged shut it opens again as wide as it was, not at the least width it had on the way.
    if (width === 0) layout.shut(side, from.width);
    from = undefined;
    layout.keep();
  }
  function key(e: KeyboardEvent) {
    const by = e.key === "ArrowRight" ? outward : e.key === "ArrowLeft" ? -outward : 0;
    if (!by) return;
    e.preventDefault();
    // One step below the least width closes it, one step from closed opens it.
    if (by < 0) layout.resize(side, width - STEP < MIN ? 0 : width - STEP);
    else layout.resize(side, width === 0 ? MIN : width + STEP);
  }
</script>

<svelte:window onresize={() => (layout.window = innerWidth)} />

{#snippet border()}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
  <div
    class={["k-split", `k-split--${side}`, from && "on"]}
    role="separator"
    aria-orientation="vertical"
    aria-label={side === "left" ? m.widthLeft() : m.widthRight()}
    aria-valuenow={width}
    aria-valuemin={0}
    aria-valuemax={layout.most(side)}
    tabindex="0"
    onpointerdown={down}
    onpointermove={move}
    onpointerup={up}
    onpointercancel={up}
    ondblclick={() => layout.reset(side)}
    onkeydown={key}
  ></div>
{/snippet}

<aside
  id="k-{side}"
  class={["k-section", `k-section--${side}`, !width && "shut", of.phone && "k-section--phone"]}
  aria-label={of.label}
>
  {#if side === "right"}{@render border()}{/if}
  <div class="k-section-in">
    <div class="k-section-head">
      <h2>{of.label}</h2>
      {#if side === "right"}
        <button
          class="k-btn k-btn--icon k-btn--ghost"
          aria-label={m.close()}
          onclick={of.close ?? (() => layout.toggle(side))}
        >
          <Icon name="x" />
        </button>
      {/if}
    </div>
    {@render of.body()}
  </div>
  {#if side === "left"}{@render border()}{/if}
</aside>
