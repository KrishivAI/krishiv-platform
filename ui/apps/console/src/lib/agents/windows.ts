// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What an agent's page opens over itself, as one import: it loads them with `Lazy` when the first one is asked for.
import Confirm from "#lib/computes/Confirm.svelte";
import FormDialog from "#lib/ui/FormDialog.svelte";
import OwnerField from "./OwnerField.svelte";
import TextField from "./TextField.svelte";

export default { Confirm, FormDialog, OwnerField, TextField };
