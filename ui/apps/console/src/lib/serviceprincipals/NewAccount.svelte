<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new service account: its name, what will use it and its role, in one window. It is made in steps (the account,
     its role, a token), so when a later one is refused the account stays and the next try goes on from there. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy } from "svelte";
  import { isNameTaken, ownerOf, purposeProblem, softwareProblem } from "#lib/agents/model.ts";
  import OwnerField from "#lib/agents/OwnerField.svelte";
  import TextField from "#lib/agents/TextField.svelte";
  import { api, body } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import * as ag from "#lib/i18n/gen/agents.ts";
  import * as m from "#lib/i18n/gen/serviceaccounts.ts";
  import { join } from "#lib/people/join.ts";
  import { type Place, placesQuery } from "#lib/people/places.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { defaultLifetime, newTokenBody } from "#lib/tokens/model.ts";
  import { type CreatedToken, serviceTokens } from "#lib/tokens/sources.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import { nameProblem, nameRefusal } from "./model.ts";

  type Use = "program" | "connect" | "agent";
  type Role = "operator" | "viewer" | "admin";
  type Account = { id: string; name: string };

  let { onmade, onclose }: { onmade: (account: Account, use: Use, token?: CreatedToken) => void; onclose: () => void } =
    $props();

  const client = useQueryClient();
  const me = createQuery(meQuery);
  // Until these are read nothing is made: an account made without a place would silently have no role.
  const every = createQuery(() => placesQuery());
  const places = $derived(every.data ?? []);

  let open = $state(true);
  let name = $state("");
  let use = $state<Use>("program");
  let picked = $state("");
  const place = $derived(places.find((p) => p.id === picked) ?? places[0]);
  let role = $state<Role>("operator");
  let owner = $state("");
  let purpose = $state("");
  let software = $state("");
  let wrong = $state({ name: "", owner: "", purpose: "", software: "" });

  // What is done already, for the next try.
  let made = $state.raw<Account | undefined>();
  let placed = $state(false);

  // The answer can come after the person went to another page: it then opens nothing.
  let left = false;
  onDestroy(() => (left = true));

  /** What was chosen when Create was pressed: the fields can change while it is made. */
  type Chosen = {
    name: string;
    use: Use;
    place: Place | undefined;
    role: Role;
    owner: string;
    purpose: string;
    software: string;
  };

  async function makeAccount({ name, use, owner, purpose, software }: Chosen): Promise<Account> {
    if (use !== "agent") return body(await api.POST("/api/v1/org/service-principals", { body: { name: name.trim() } }));
    const by = ownerOf(owner);
    if (!by) throw new Error(ag.ownerRequired());
    return body(
      await api.POST("/api/v1/org/agents", {
        body: {
          name: name.trim(),
          owner: by,
          purpose: purpose.trim(),
          ...(software.trim() ? { software: software.trim() } : {}),
        },
      }),
    );
  }

  async function giveRole(account: Account, ws: string, { use, role }: Chosen) {
    if (use === "agent") {
      body(await api.POST("/api/v1/w/{ws}/agents", { params: { path: { ws } }, body: { agent: account.id } }));
      return;
    }
    await join(ws, account.id);
    body(
      await api.PUT("/api/v1/w/{ws}/role-bindings/{principal}", {
        params: { path: { ws, principal: account.id } },
        body: { roles: [role] },
      }),
    );
  }

  const create = createMutation(() => ({
    ...SECRET,
    mutationFn: async (chosen: Chosen) => {
      const { use, place, role } = chosen;
      const account = made ?? (await makeAccount(chosen));
      made = { id: account.id, name: account.name };
      if (place && !placed) await giveRole(made, place.id, chosen);
      placed = true;
      if (use !== "program") return { account: made };
      const days = defaultLifetime(me.data?.max_token_lifetime_days ?? 365);
      const scope = place && role === "viewer" ? "read" : "write";
      const token = await serviceTokens(made.id).create(newTokenBody(made.name, scope, "", days, Date.now()));
      return { account: made, token };
    },
    onSuccess: (answer: { account: Account; token?: CreatedToken }, { use }: Chosen) => {
      // The token's secret goes to the window that shows it and stays nowhere else.
      create.reset();
      if (left) return;
      open = false;
      onmade(answer.account, use, answer.token);
    },
    onSettled: (_data, _error, { place }) =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.servicePrincipalAll() }),
        client.invalidateQueries({ queryKey: keys.agentAll() }),
        ...(place ? [place.id, place.name] : []).flatMap((at) => [
          client.invalidateQueries({ queryKey: keys.accessMembers(at) }),
          client.invalidateQueries({ queryKey: keys.accessRoles(at) }),
        ]),
      ]),
  }));

  const taken = $derived.by(() => {
    if (made || !create.isError) return "";
    if (isNameTaken(create.error)) return m.nameTaken();
    return nameRefusal(create.error, name.trim()) ? m.nameTaken() : "";
  });

  function submit() {
    if (!every.data) return;
    if (!made) {
      const agent = use === "agent";
      wrong = {
        name: nameProblem(name) ?? "",
        owner: agent && !ownerOf(owner) ? ag.ownerRequired() : "",
        purpose: agent ? (purposeProblem(purpose) ?? "") : "",
        software: agent ? (softwareProblem(software) ?? "") : "",
      };
      if (Object.values(wrong).some(Boolean)) return;
    }
    create.mutate({ name, use, place, role, owner, purpose, software });
  }
</script>

<FormDialog
  bind:open
  look="window"
  title={m.newLong()}
  action={made ? m.goOn() : m.create()}
  busy={create.isPending || !every.data}
  locked={create.isPending}
  onsubmit={submit}
  onclose={() => {
    if (create.isIdle || create.isError) onclose();
  }}
>
  {#if !made}
    <Field label={m.name()} hint={m.nameHelp()} error={wrong.name || taken || undefined}>
      {#snippet control(at)}
        <input class="k-input" {...at} bind:value={name} autocomplete="off" spellcheck="false" />
      {/snippet}
    </Field>
    <Radios
      label={m.use()}
      options={[
        { value: "program", label: m.useProgram(), line: m.useProgramLine() },
        { value: "connect", label: m.useConnect(), line: m.useConnectLine() },
        { value: "agent", label: m.useAgent(), line: m.useAgentLine() },
      ]}
      bind:value={use}
    />
    {#if use === "agent"}
      <OwnerField bind:value={owner} help={ag.ownerHelp()} error={wrong.owner} />
      <TextField bind:value={purpose} label={ag.purposeLabel()} help={ag.purposeHelp()} error={wrong.purpose} />
      <TextField bind:value={software} label={ag.softwareLabel()} help={ag.softwareHelp()} error={wrong.software} />
    {/if}
  {/if}
  {#if every.isLoadingError}
    <ErrorState read error={every.error} onRetry={() => every.refetch()} />
  {:else if !every.data}
    <Loading lines={3} />
  {:else if place && !placed}
    {#if places.length > 1}
      <Field label={m.where()}>
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select class="k-select" {...at} bind:value={() => place.id, (v) => (picked = v)}>
              {#each places as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
            </select><Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
    {/if}
    {#if use === "agent"}
      <p class="muted">{m.agentRole()}</p>
    {:else}
      <Radios
        label={m.role()}
        options={[
          { value: "operator", label: m.operator(), line: m.operatorHelp() },
          { value: "viewer", label: m.viewer(), line: m.viewerHelp() },
          { value: "admin", label: m.admin(), line: m.adminHelp() },
        ]}
        bind:value={role}
      />
    {/if}
  {/if}
  {#snippet notice()}
    {#if create.isError && !taken}
      <ErrorState
        error={create.error}
        title={!made
          ? m.createFailed()
          : placed
            ? m.halfTokenTitle({ name: made.name })
            : m.halfTitle({ name: made.name })}
        hint={made ? m.halfBody() : undefined}
      />
    {/if}
  {/snippet}
</FormDialog>
