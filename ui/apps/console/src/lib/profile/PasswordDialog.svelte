<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Change your password: the current one and the new one twice. Loaded when first opened, for
     the page's size budget. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import { MIN_PASSWORD, onlySpaces, tooShort } from "#lib/auth/password.ts";
  import * as m from "#lib/i18n/gen/profile.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";

  let {
    open = $bindable(false),
    onsend,
    onchanged,
  }: {
    open?: boolean;
    /** The form is sent: what the page said of an earlier action no longer holds. */
    onsend: () => void;
    /** The server took the new password; the dialog is closed. */
    onchanged: () => void;
  } = $props();

  const id = $props.id();
  // A refused field gets the focus, so that a screen reader says it with its error.
  const focusOn = (field: string) => document.getElementById(`${id}-${field}`)?.focus();
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  let current = $state("");
  let next = $state("");
  let repeat = $state("");
  type PasswordField = "pw-now" | "pw-new" | "pw-again";
  let passwordError = $state<{ at: PasswordField; text: string } | undefined>();
  const errorAt = (at: PasswordField) => (passwordError?.at === at ? passwordError.text : undefined);
  function refuse(at: PasswordField, text: string) {
    passwordError = { at, text };
    focusOn(at);
  }
  // Closing the dialog, by a change or Cancel, empties the three fields; the mutation keeps no password either.
  // Opening it drops the refusal of a change that was answered after Cancel.
  $effect(() => {
    passwordError = undefined;
    if (!open) {
      current = next = repeat = "";
      untrack(() => changePassword.reset());
    }
  });
  const changePassword = createMutation(() => ({
    ...SECRET,
    mutationFn: async (change: { current: string; new: string }) => {
      await api.POST("/api/v1/me/credentials/password:change", { body: change });
    },
    onMutate: () => {
      onsend();
      passwordError = undefined;
    },
    onSuccess: () => {
      open = false;
      onchanged();
      changePassword.reset();
    },
    onError: (error: unknown) => {
      if (isCode(error, /^(krishiv_)?wrong_password$/i)) refuse("pw-now", m.passwordWrong());
      else if (isCode(error, /^(krishiv_)?password_sign_in_off$/i)) refuse("pw-new", m.passwordOff());
      else refuse("pw-new", m.passwordFailed({ reason: reason(error) }));
      changePassword.reset();
    },
  }));
  const isCode = (error: unknown, code: RegExp) =>
    error instanceof ApiError && [error.errorClass, error.code].some((c) => code.test(c));
  function confirmPassword() {
    if (current === "") refuse("pw-now", m.passwordCurrentNeeded());
    else if (tooShort(next)) refuse("pw-new", m.passwordShort({ count: MIN_PASSWORD }));
    else if (onlySpaces(next)) refuse("pw-new", m.passwordBlank());
    else if (next !== repeat) refuse("pw-again", m.passwordMismatch());
    else changePassword.mutate({ current, new: next });
  }
</script>

<FormDialog
  bind:open
  title={m.passwordTitle()}
  action={m.changePassword()}
  busy={changePassword.isPending}
  onsubmit={confirmPassword}
>
  <p>{m.passwordBody()}</p>
  <Field label={m.passwordCurrent()} id="{id}-pw-now" error={errorAt("pw-now")}>
    {#snippet control(at)}
      <input class="k-input" type="password" {...at} bind:value={current} autocomplete="current-password" />
    {/snippet}
  </Field>
  <Field
    label={m.passwordNew()}
    id="{id}-pw-new"
    error={errorAt("pw-new")}
    help={m.passwordShort({ count: MIN_PASSWORD })}
  >
    {#snippet control(at)}
      <input class="k-input" type="password" {...at} bind:value={next} autocomplete="new-password" />
    {/snippet}
  </Field>
  <Field label={m.passwordRepeat()} id="{id}-pw-again" error={errorAt("pw-again")}>
    {#snippet control(at)}
      <input class="k-input" type="password" {...at} bind:value={repeat} autocomplete="new-password" />
    {/snippet}
  </Field>
</FormDialog>
