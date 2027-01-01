// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Opens the list of keys over any page. Loaded when first asked for: the frame and the palette only name it.
import { mount, unmount } from "svelte";
import KeyList from "./KeyList.svelte";

let shown: Record<string, unknown> | undefined;

export function showKeyList(): void {
  if (shown) return;
  const list = mount(KeyList, {
    target: document.body,
    props: {
      onclosed: () => {
        shown = undefined;
        void unmount(list);
      },
    },
  });
  shown = list;
}
