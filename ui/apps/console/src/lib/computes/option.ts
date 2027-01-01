// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A compute as one line of a plain list: what choosing it means (its size, whether it runs, its price) in the words of
// the picker in the toolbar.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/compute-state.ts";
import { price, stateView } from "./state.ts";

type Compute = components["schemas"]["Compute"];
type ComputeSize = components["schemas"]["ComputeSize"];

/** `nightly, M, Stopped, 2 credits an hour`; `name` is what the list calls it. */
export function computeOption(
  name: string,
  c: Pick<Compute, "size" | "state"> | undefined,
  sizes: readonly ComputeSize[] | undefined,
): string {
  if (!c) return name;
  const cost = price(sizes?.find((z) => z.name === c.size));
  const meta = m.pickerMeta({ size: c.size, state: stateView(c.state).word });
  return [name, meta, ...(cost ? [m.pickerPrice({ price: cost })] : [])].join(", ");
}
