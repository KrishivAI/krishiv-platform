// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Opens the list of keys over any page. Loaded when first asked for: the frame and the palette only name it.
import { mount, unmount } from "svelte";
import KeyList from "./KeyList.svelte";

let shown: Record<string, unknown> | undefined;

/** `creates`: "+ New" is on the page, so its key is listed. */
export function showKeyList(creates: boolean): void {
  if (shown) return;
  const list = mount(KeyList, {
    target: document.body,
    props: {
      creates,
      onclosed: () => {
        shown = undefined;
        void unmount(list);
      },
    },
  });
  shown = list;
}
