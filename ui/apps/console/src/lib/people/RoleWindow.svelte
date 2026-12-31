<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The role somebody has in a workspace: a person, a team or a service account. Who is not a member yet becomes one. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/personchange.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import { addRoleWord, roleWord } from "./state.ts";

  type Role = "viewer" | "operator" | "admin";
  const ROLES: readonly Role[] = ["viewer", "operator", "admin"];

  let {
    who,
    place,
    named,
    own,
    through,
    onsaved,
    onclose,
  }: {
    who: { id: string; name: string };
    place: { id: string; name: string };
    /** There are several workspaces, so this one is named. */
    named: boolean;
    /** The role they have themselves; `undefined`: they are not a member of the workspace. */
    own?: string | undefined;
    /** A role their teams give them, whatever is chosen here. */
    through?: { role: string; teams: readonly string[] } | undefined;
    onsaved: (role: string) => void;
    onclose: () => void;
  } = $props();

  const client = useQueryClient();
  let open = $state(true);
  let role = $state<Role>(untrack(() => ROLES.find((r) => r === own) ?? "viewer"));

  const save = createMutation(() => ({
    mutationFn: async (next: Role) => {
      if (own === undefined)
        body(
          await api.POST("/api/v1/w/{ws}/members", { params: { path: { ws: place.id } }, body: { principal: who.id } }),
        );
      body(
        await api.PUT("/api/v1/w/{ws}/role-bindings/{principal}", {
          params: { path: { ws: place.id, principal: who.id } },
          body: { roles: [next] },
        }),
      );
    },
    onSuccess: (_, next) => {
      onsaved(addRoleWord(next));
      open = false;
    },
    // A membership that was made stands when the role was refused: `own` is then read again, and the next try goes on
    // from there.
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.personAll() }),
        client.invalidateQueries({ queryKey: keys.teamAll() }),
        // Access reads under the name its links use; `{ws}` takes the id or the name.
        ...[place.id, place.name].flatMap((at) => [
          client.invalidateQueries({ queryKey: keys.accessMembers(at) }),
          client.invalidateQueries({ queryKey: keys.accessRoles(at) }),
          client.invalidateQueries({ queryKey: keys.grantAll(at) }),
        ]),
      ]),
  }));
</script>

<FormDialog
  bind:open
  look="window"
  title={named ? m.roleTitleIn({ name: who.name, workspace: place.name }) : m.roleTitle({ name: who.name })}
  action={m.save()}
  busy={save.isPending}
  onsubmit={() => {
    if (role === own) open = false;
    else save.mutate(role);
  }}
  {onclose}
>
  <Radios
    label={m.role()}
    options={[
      { value: "viewer", label: addRoleWord("viewer"), line: m.viewerLine() },
      { value: "operator", label: addRoleWord("operator"), line: m.operatorLine() },
      { value: "admin", label: addRoleWord("admin"), line: m.adminLine() },
    ]}
    bind:value={role}
  />
  {#if through}
    <p class="muted">{m.alsoThrough({ teams: through.teams.join(", "), role: roleWord(through.role) })}</p>
  {/if}
  {#snippet notice()}{#if save.isError}<ErrorState error={save.error} />{/if}{/snippet}
</FormDialog>
