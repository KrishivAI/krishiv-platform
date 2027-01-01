// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pages of the settings a person may open, whether an address is the workspace's or the organization's. The
// overview (`/w/{ws}/settings`) and a phone's "More" both list them from here. Apart from `menu.ts`, so a workspace
// page does not load it (U5's 90 KB).
import * as m from "#lib/i18n/gen/admin.ts";
import { SECRETS_SERVED } from "#lib/secrets/served.ts";
import type { IconName } from "#lib/ui/icons.ts";
import { WEBHOOKS_SERVED } from "#lib/webhooks/served.ts";
import { shownMenu, workspaceBase } from "./menu.ts";

export interface SettingsOf {
  /** The workspace whose settings these are; `undefined` where there is none. */
  readonly ws: string | undefined;
  /** The pages the server names for this person in the workspace; `undefined` where it does not say. */
  readonly ids: readonly string[] | undefined;
  /** Whether the person administers the organization. */
  readonly org: boolean;
  /** `severalWorkspaces()`. */
  readonly several: boolean | undefined;
  /** Whether the server has a feature flag; without one the page is not listed. */
  readonly flags?: boolean;
}

/** `path` is the whole path, before the console's own base is applied. */
export interface SettingsPage {
  readonly id: string;
  readonly icon: IconName;
  readonly path: string;
  readonly label: string;
}

export interface SettingsPages {
  /** Who gets in. */
  readonly access: readonly SettingsPage[];
  /** What runs, what it uses and whether it works. */
  readonly running: readonly SettingsPage[];
  /** What few people change. */
  readonly more: readonly SettingsPage[];
}

/** The overview of a workspace's settings. */
export const overviewPath = (ws: string): string => `${workspaceBase(ws)}/settings`;

/**
 * A page both sides have (the audit log) opens the workspace's side where the person may see it. Whoever does not
 * administer the organization has the workspace's own list of people under "People".
 */
export function settingsPages({ ws, ids, org, several, flags }: SettingsOf): SettingsPages {
  const base = workspaceBase(ws ?? "");
  const own = new Set(
    ws === undefined
      ? []
      : shownMenu(ids)
          .find((e) => e.id === "admin")
          ?.pages?.map((p) => p.id),
  );
  const pages = (...all: (SettingsPage | false | undefined)[]) => all.filter((p) => !!p);
  const page = (id: string, icon: IconName, path: string, label: string): SettingsPage => ({ id, icon, path, label });
  const settings = own.has("settings");
  return {
    access: pages(
      org
        ? page("people", "users", "/org/people", m.people())
        : own.has("access") && page("people", "users", `${base}/access`, m.people()),
      org && page("service-accounts", "key", "/org/service-principals", m.serviceAccounts()),
      org && page("sign-in", "lock", "/org/sign-in", m.signIn()),
    ),
    running: pages(
      own.has("computes") && page("computes", "cpu", `${base}/computes`, m.computes()),
      own.has("usage") && page("usage", "usage", `${base}/usage`, m.usage()),
      own.has("audit")
        ? page("audit", "audit", `${base}/audit`, m.auditLog())
        : org && page("audit", "audit", "/org/audit", m.auditLog()),
      org && page("system", "shield", "/org/system", m.system()),
    ),
    more: pages(
      org && own.has("access") && page("access", "users", `${base}/access?tab=reach`, m.reach()),
      settings && page("settings", "sliders", `${base}/settings/general`, m.general()),
      settings && SECRETS_SERVED && page("secrets", "key", `${base}/settings/secrets`, m.secrets()),
      settings && WEBHOOKS_SERVED && page("webhooks", "bell", `${base}/settings/webhooks`, m.webhooks()),
      org && page("mail", "mail", "/org/mail", m.mail()),
      org && page("quotas", "usage", "/org/quotas", m.quotas()),
      org && flags && page("flags", "code", "/org/flags", m.flags()),
      // With one workspace it is a tab of the general settings, for who may open those. Where the server does not say
      // what the person may open, those show no tabs.
      org &&
        (several || !settings || ids === undefined) &&
        page("organization", "home", "/org/settings", m.organization()),
      org && several && page("workspaces", "layers", "/org/workspaces", m.workspaces()),
      org && several && own.has("audit") && page("organization-audit", "audit", "/org/audit", m.organizationAudit()),
    ),
  };
}
