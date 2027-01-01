// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The class of the failed line's number in the editor's gutter.
import { GutterMarker } from "@codemirror/view";

class FailedNumber extends GutterMarker {
  override elementClass = "cm-k-error-n";
}
export const failedNumber = new FailedNumber();
