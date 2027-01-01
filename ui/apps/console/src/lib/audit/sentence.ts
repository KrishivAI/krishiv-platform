// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// An audit record in plain words: "Asha Rao made the job nightly". An action is a verb and a thing (`job.create`), so
// the sentence is put together from both; what does not read well that way has a sentence of its own.
import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
import { UUID, uuidOf } from "#lib/catalog/owner.ts";
import * as m from "#lib/i18n/gen/audit-words.ts";
import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
import { dayText } from "#lib/day.ts";
import { joined } from "#lib/settings/joined.ts";
import type { IconName } from "#lib/ui/icons.ts";
import { partyName, type AuditEntry } from "./model.ts";

type Names = ReadonlyMap<string, string>;
type Said = { who: string; what: string; other: string };
/** What was done, and the same as something that could not be done. */
type Phrase = readonly [did: (p: Said) => string, to: (p: Said) => string];

const MAKE: Phrase = [m.didMake, m.toMake];
const DELETE: Phrase = [m.didDelete, m.toDelete];
const CHANGE: Phrase = [m.didChange, m.toChange];
const RESTORE: Phrase = [m.didRestore, m.toRestore];
const RUN: Phrase = [m.didRun, m.toRun];
const CANCEL: Phrase = [m.didCancel, m.toCancel];
const STOP: Phrase = [m.didStop, m.toStop];
const READ: Phrase = [m.didRead, m.toRead];
const DOWNLOAD: Phrase = [m.didDownload, m.toDownload];
const DECLINE: Phrase = [m.didDecline, m.toDecline];
const SUSPEND: Phrase = [m.didSuspend, m.toSuspend];
const REACTIVATE: Phrase = [m.didReactivate, m.toReactivate];
const SIGN_IN: Phrase = [m.didSignIn, m.toSignIn];
const ADD_WAY: Phrase = [m.didAddWay, m.toAddWay];
const USE_TOKEN: Phrase = [m.didUseToken, m.toUseToken];
const COMMIT: Phrase = [m.didCommit, m.toCommit];
/** `table.load` is about a volume; what became of its files is in the record's mode. */
const LOAD: Phrase = [m.didLoad, m.toLoad];
const LOADS: Record<string, Phrase> = {
  preview: [m.didPreview, m.toPreview],
  create: [m.didLoadNew, m.toLoadNew],
  append: [m.didLoadMore, m.toLoadMore],
};
const STARTED: Record<string, Phrase[0]> = {
  preview: m.startedPreview,
  create: m.startedLoadNew,
  append: m.startedLoadMore,
};

const VERBS: Record<string, Phrase> = {
  create: MAKE,
  register: MAKE,
  install: MAKE,
  declare: MAKE,
  file: MAKE,
  delete: DELETE,
  drop: DELETE,
  remove: DELETE,
  discard: DELETE,
  purge: [m.didPurge, m.toPurge],
  update: CHANGE,
  set: CHANGE,
  resize: CHANGE,
  assign: CHANGE,
  unassign: CHANGE,
  rename: [m.didRename, m.toRename],
  undrop: RESTORE,
  undelete: RESTORE,
  restore: RESTORE,
  recover: RESTORE,
  start: [m.didStart, m.toStart],
  stop: STOP,
  end: STOP,
  expire: STOP,
  restart: [m.didRestart, m.toRestart],
  run: RUN,
  backfill: RUN,
  repair: [m.didRerun, m.toRerun],
  retry: [m.didRerun, m.toRerun],
  pause: [m.didPause, m.toPause],
  resume: [m.didResume, m.toResume],
  cancel: CANCEL,
  read: READ,
  download: DOWNLOAD,
  upload: [m.didUpload, m.toUpload],
  move: [m.didMove, m.toMove],
  approve: [m.didApprove, m.toApprove],
  decline: DECLINE,
  reject: DECLINE,
  accept: [m.didAccept, m.toAccept],
  apply: [m.didAccept, m.toAccept],
  withdraw: [m.didWithdraw, m.toWithdraw],
  suspend: SUSPEND,
  deactivate: SUSPEND,
  reactivate: REACTIVATE,
  transfer: [m.didTransfer, m.toTransfer],
  test: [m.didTest, m.toTest],
  deploy: [m.didDeploy, m.toDeploy],
  validate: [m.didCheck, m.toCheck],
  dismiss: [m.didDismiss, m.toDismiss],
  rotate: [m.didReplace, m.toReplace],
  lift: [m.didLift, m.toLift],
};

const GIVE: Phrase = [m.didGive, m.toGive];
const TAKE: Phrase = [m.didTake, m.toTake];
const ADD: Phrase = [m.didAddMember, m.toAddMember];
const REMOVE: Phrase = [m.didRemoveMember, m.toRemoveMember];
const ROLE: Phrase = [m.didRole, m.toRole];

const WHOLE: Record<string, Phrase> = {
  "session.sign_in": SIGN_IN,
  "session.oidc_begin": [m.didStartSso, m.toStartSso],
  "session.passkey_begin": [m.didStartPasskey, m.toStartPasskey],
  "session.device_start": [m.didStartDevice, m.toStartDevice],
  "session.sign_out": [m.didSignOut, m.toSignOut],
  "session.delete": [m.didSignOut, m.toSignOut],
  "session.revoke_all": [m.didSignOutAll, m.toSignOutAll],
  "person.add": [m.didInvite, m.toInvite],
  "person.reinvite": [m.didInviteAgain, m.toInviteAgain],
  "person.accept": [m.didJoin, m.toJoin],
  "person.reset_credentials": [m.didResetSignIn, m.toResetSignIn],
  "person.reset_second_step": [m.didResetSignIn, m.toResetSignIn],
  "team.member_add": ADD,
  "team.member_remove": REMOVE,
  "workspace.member_add": ADD,
  "workspace.member_remove": REMOVE,
  "agent_membership.create": MAKE,
  "grant.create": GIVE,
  "grant.update": [m.didGiveEnd, m.toGiveEnd],
  "grant.delete": TAKE,
  "org_grant.create": GIVE,
  "org_grant.delete": TAKE,
  "role_binding.set": ROLE,
  "org_role_binding.set": ROLE,
  "access_request.create": [m.didAsk, m.toAsk],
  "access.explain": [m.didExplain, m.toExplain],
  "audit.search": [m.didSearchAudit, m.toSearchAudit],
  "credential.enrol": ADD_WAY,
  "credential.passkey_begin": ADD_WAY,
  "credential.totp_begin": ADD_WAY,
  "credential.update": [m.didChangeWay, m.toChangeWay],
  "credential.delete": [m.didRemoveWay, m.toRemoveWay],
  "token.device_approve": [m.didApproveDevice, m.toApproveDevice],
  "token.device_deny": [m.didDenyDevice, m.toDenyDevice],
  "token.act_as": USE_TOKEN,
  "token.compute": USE_TOKEN,
  "token.exchange": USE_TOKEN,
  "token.gateway": USE_TOKEN,
  "token.issue": USE_TOKEN,
  "token.statement": USE_TOKEN,
  "mcp_token.issue": USE_TOKEN,
  "table.load": LOAD,
  "table.commit": [m.didChangeData, m.toChangeData],
  "table.maintenance.update": [m.didUpkeep, m.toUpkeep],
  "workspace.maintenance.update": [m.didUpkeep, m.toUpkeep],
  "job.output.read": [m.didReadOutput, m.toReadOutput],
  "result.download": [m.didDownloadResult, m.toDownloadResult],
  "me.update": [m.didMe, m.toMe],
  "organization.setup": [m.didSetUp, m.toSetUp],
  "sample.install": [m.didSamples, m.toSamples],
  "records.partition_drop": [m.didOldRecords, m.toOldRecords],
  "git.commit": COMMIT,
  "git.push": [m.didPush, m.toPush],
  "git.pull": [m.didPull, m.toPull],
  "file.commit": COMMIT,
  "notebook_session.switch_compute": [m.didSwitchCompute, m.toSwitchCompute],
};

type Kind = readonly [icon: IconName, plain: () => string, named?: (p: { name: string }) => string];
const POLICY: Kind = ["sliders", m.aPolicy, m.thePolicy];
const RULE: Kind = ["shield", m.aRule, m.theRule];
const SECRET: Kind = ["lock", m.aSecret, m.theSecret];
const SETTING: Kind = ["sliders", m.aSetting, m.theSetting];
const TOKEN: Kind = ["key", m.aToken, m.theToken];
const QUOTA: Kind = ["sliders", m.aQuota];
const FLAG: Kind = ["sliders", m.aFlag, m.theFlag];
const AGENT: Kind = ["user", m.anAgent, m.theAgent];
const ALERT: Kind = ["bell", m.anAlert, m.theAlert];
const PROPOSAL: Kind = ["file", m.aProposal];
const PROJECT: Kind = ["folder", m.aProject, m.theProject];
const PERSON: Kind = ["user", m.aPerson, m.thePerson];
const TAG: Kind = ["folder", m.aTag, m.theTag];

const KINDS: Record<string, Kind> = {
  access_request: ["key", m.anAccessRequest],
  agent: AGENT,
  agent_limits: AGENT,
  agent_settings: AGENT,
  agent_membership: AGENT,
  agent_credential: TOKEN,
  alert: ALERT,
  alert_rule: ALERT,
  backfill: ["jobs", m.aBackfill],
  backup: ["layers", m.aBackup],
  backup_schedule: ["layers", m.aBackupSchedule],
  branch: ["code", m.aBranch, m.theBranch],
  budget: ["usage", m.aBudget, m.theBudget],
  catalog: ["db", m.aCatalog, m.theCatalog],
  compute: ["cpu", m.aCompute, m.theCompute],
  compute_policy: POLICY,
  connection: ["layers", m.aConnection, m.theConnection],
  cost_tag: TAG,
  dashboard: ["dash", m.aDashboard, m.theDashboard],
  external_location: ["folder", m.aLocation, m.theLocation],
  file: ["file", m.aFile, m.theFile],
  flag: FLAG,
  flag_rule: FLAG,
  function: ["code", m.aFunction, m.theFunction],
  job: ["jobs", m.aJob, m.theJob],
  legal_hold: ["lock", m.aHold, m.theHold],
  notebook: ["file", m.aNotebook, m.theNotebook],
  notebook_session: ["file", m.aSession],
  kernel: ["file", m.aSession],
  oidc_provider: ["lock", m.aProvider, m.theProvider],
  organization: ["home", m.anOrganization],
  org_mail: ["mail", m.theMailServer],
  organization_quota: QUOTA,
  org_setting: SETTING,
  person: PERSON,
  user: PERSON,
  principal: PERSON,
  pipeline: ["pipe", m.aPipeline, m.thePipeline],
  policy: RULE,
  program_secret: SECRET,
  project_deployment: PROJECT,
  project_target: PROJECT,
  project_target_name: PROJECT,
  proposal: PROPOSAL,
  mcp_proposal: PROPOSAL,
  query: ["code", m.aQuery],
  mcp_statement: ["code", m.aQuery],
  quota: QUOTA,
  result_share: ["code", m.aShare],
  retention: ["layers", m.aRetention],
  run: ["jobs", m.aRun],
  saved_query: ["code", m.aSavedQuery, m.theSavedQuery],
  schema: ["folder", m.aSchema, m.theSchema],
  secret: SECRET,
  service_principal: ["key", m.anAccount, m.theAccount],
  storage_credential: ["key", m.aStorageKey, m.theStorageKey],
  table: ["table", m.aTable, m.theTable],
  tag: TAG,
  team: ["users", m.aTeam, m.theTeam],
  token: TOKEN,
  trust_rule: ["key", m.aTrustRule],
  view: ["table", m.aView, m.theView],
  volume: ["folder", m.aVolume, m.theVolume],
  webhook: ["bell", m.aWebhook, m.theWebhook],
  install_authority: ["key", m.anInstallKey],
  workspace: ["home", m.aWorkspace, m.theWorkspace],
  workspace_setting: SETTING,
};

/** What an action's name does not say: these are about the object the record names, whatever it is. */
const OF_OBJECT = new Set(["object", "access", "purge", "certification", "tag"]);
const ICONS: Record<string, IconName> = {
  session: "user",
  credential: "lock",
  grant: "key",
  org_grant: "key",
  role_binding: "users",
  org_role_binding: "users",
  audit: "audit",
  access: "key",
  git: "code",
  me: "user",
  result: "down",
  table: "table",
};
const CAN: Record<string, () => string> = {
  USE: m.canUse,
  READ: m.canRead,
  SELECT: m.canRead,
  WRITE: m.canWrite,
  RUN: m.canRun,
  CREATE: m.canCreate,
  MANAGE: m.canManage,
};
const CATALOGUE = new Set(["table", "view", "schema", "volume", "function"]);

const own = <T>(map: Record<string, T>, key: string): T | undefined => (Object.hasOwn(map, key) ? map[key] : undefined);
const words = (raw: string) =>
  raw
    .replace(/^KRISHIV_/, "")
    .replaceAll(/[_.]+/g, " ")
    .toLowerCase();
const upper = (text: string) => text.charAt(0).toLocaleUpperCase(locale()) + text.slice(1);

/** A detail of a record that is a text. */
function detail(e: { readonly details?: unknown }, key: string): string {
  const all = e.details as Record<string, unknown> | null | undefined;
  const value = all && Object.hasOwn(all, key) ? all[key] : undefined;
  return typeof value === "string" ? value : "";
}

/** The names once more, by the UUID in each id: a record may have either. */
const BY_UUID = new WeakMap<Names, Names>();
function nameById(id: string, names: Names): string | undefined {
  if (!UUID.test(id)) return names.get(id);
  let byUuid = BY_UUID.get(names);
  if (!byUuid) BY_UUID.set(names, (byUuid = new Map([...names].map(([key, name]) => [uuidOf(key), name]))));
  return byUuid.get(id);
}
/** An id says nobody's name. */
const isId = (text: string) => UUID.test(text) || /^[a-z]+_[0-9a-z]{20,}$/.test(text);

/** Whom an action was about besides its object: who got the access, or joined the team. */
function otherOf(e: AuditEntry, names: Names): string {
  for (const key of ["grantee", "grantee_id", "principal", "principal_id"]) {
    const value = detail(e, key);
    if (value) return nameById(value, names) ?? (isId(value) ? m.somebody() : value);
  }
  const member = e.changes?.find((c) => c.field === "member");
  const value = member?.to ?? member?.from;
  if (typeof value === "string") return nameById(value, names) ?? (isId(value) ? m.somebody() : value);
  return (e.object?.kind === "principal" && names.get(e.object.id ?? "")) || m.somebody();
}

/** The table a load made or added to: what the record is about to its reader. */
const loadedInto = (e: AuditEntry) => (e.action === "table.load" ? detail(e, "target") : "");
/** Whether the record's name is that of its object: a load names the table, and its object is the volume of the file. */
export const namesObject = (e: AuditEntry) => !loadedInto(e);
const fullName = (e: AuditEntry, names: Names) =>
  loadedInto(e) || e.object?.name || names.get(e.object?.id ?? "") || "";
const lastPart = (e: AuditEntry, name: string) =>
  CATALOGUE.has(e.object?.kind ?? "") ? name.slice(name.lastIndexOf(".") + 1) : name;

function thingOf(e: AuditEntry, names: Names): { kind: Kind | undefined; what: string } {
  const resource = e.action.slice(0, e.action.indexOf("."));
  const ofObject = OF_OBJECT.has(resource) || (e.action === "table.load" && !loadedInto(e));
  const kind = own(KINDS, ofObject ? (e.object?.kind ?? "") : resource) ?? own(KINDS, e.object?.kind ?? "");
  const name = lastPart(e, fullName(e, names));
  // With one workspace no page says its name: it is the organization to whoever reads this.
  if (kind === KINDS.workspace && !severalWorkspaces()) return { kind, what: m.anOrganization() };
  if (name && kind?.[2]) return { kind, what: kind[2]({ name }) };
  return { kind, what: kind?.[1]() ?? (name || m.something()) };
}

/** Who did it, as the sentence starts. */
export function whoOf(e: AuditEntry): string {
  if (e.principal) return partyName(e.principal);
  // Whoever only starts to sign in is not known yet.
  const starts = /^session\.(oidc_begin|passkey_begin|device_start)$/.test(e.action);
  return e.outcome === "allowed" && !starts ? m.platform() : m.someone();
}

export const isRead = (e: AuditEntry) =>
  ["table.read", "view.read", "access.deny"].includes(e.action) ||
  (e.action === "table.load" && detail(e, "mode") === "preview");

function phraseOf(e: AuditEntry) {
  if (e.action === "audit.search" && detail(e, "principal")) return [m.didSearchAuditOf, m.toSearchAuditOf] as const;
  if (e.action === "table.load") return own(LOADS, detail(e, "mode")) ?? LOAD;
  return own(WHOLE, e.action) ?? own(VERBS, e.action.slice(e.action.indexOf(".") + 1));
}

/** What a heading is made from: a record, or only the outcome somebody looks for. */
interface Titled {
  readonly outcome: string;
  readonly action?: string;
  readonly details?: unknown;
}
/** A load is written down when it is accepted, and once more when it has ended: only the second says whether it worked. */
const isStart = (e: Titled) =>
  e.outcome === "allowed" && e.action === "table.load" && detail(e, "state") === "accepted";

/** What was done or asked for, without who: "Read main.hr.salaries", "Make the job nightly". */
export function whatOf(e: AuditEntry, names: Names): string {
  const what = (isRead(e) && fullName(e, names)) || thingOf(e, names).what;
  return upper(phraseOf(e)?.[1]({ who: "", what, other: otherOf(e, names) }) ?? words(e.action));
}

/** What a record is about, by name; "" when nothing names it. */
export const nameOf = (e: AuditEntry, names: Names): string => lastPart(e, fullName(e, names));

/** "Asha Rao made the job nightly", "Priya Shah was refused main.hr.salaries". */
export function sentence(e: AuditEntry, names: Names): string {
  const who = whoOf(e);
  if (e.outcome === "denied" && isRead(e))
    return m.refusedOf({ who, what: fullName(e, names) || thingOf(e, names).what });
  const said = { who, what: thingOf(e, names).what, other: otherOf(e, names) };
  const phrase = phraseOf(e);
  if (!phrase) return m.unknownAction({ who, action: words(e.action) });
  if (isStart(e)) return (own(STARTED, detail(e, "mode")) ?? m.startedLoad)(said);
  if (e.outcome === "allowed") return phrase[0](said);
  const asked = { who, do: phrase[1](said) };
  // Nobody forbids a person to sign in: the password or the code was wrong.
  return e.outcome === "denied" && !e.action.startsWith("session.") ? m.notAllowed(asked) : m.couldNot(asked);
}

/** Why it was refused or failed, in words; "" when the record does not say. */
export function reasonOf(e: AuditEntry): string {
  const reason = e.reason_class ?? "";
  if (/no_?grant|permission_?denied|forbidden/i.test(reason) || (!reason && e.outcome === "denied" && isRead(e)))
    return m.noAccess();
  return words(reason);
}

/** The line under the sentence: why, where, how much, through whom, how often. */
export function lineOf(e: AuditEntry, names: Names, now: number): string {
  const parts: string[] = [];
  const name = fullName(e, names);
  const dot = name.lastIndexOf(".");
  const gives = /(^|_)grant\./.test(e.action);
  if (e.outcome !== "allowed") parts.push(reasonOf(e));
  if (gives) {
    const can = own(CAN, (e.privilege ?? changed(e, "privilege")).toUpperCase());
    const what = name || thingOf(e, names).what;
    parts.push(can ? m.can({ can: can(), what }) : m.inPlace({ place: what }));
    const until = detail(e, "expires_at") || changed(e, "expires_at");
    if (Number.isFinite(Date.parse(until))) parts.push(m.until({ day: dayText(until, now, locale(), timeZone()) }));
  } else if (CATALOGUE.has(e.object?.kind ?? "") && dot > 0 && !(e.outcome === "denied" && isRead(e)))
    parts.push(m.inPlace({ place: name.slice(0, dot) }));
  const was = e.changes?.find((c) => c.field === "name")?.from;
  if (typeof was === "string" && was) parts.push(m.was({ name: was }));
  else if (e.action.endsWith("role_binding.set") && detail(e, "roles"))
    parts.push(m.now({ role: detail(e, "roles").replaceAll(",", ", ") }));
  else if (/\.(update|set)$/.test(e.action) && !gives && e.changes?.length)
    parts.push(m.fields({ fields: joined(e.changes.slice(0, 3).map((c) => words(c.field))) }));
  if (e.actor && e.actor.id !== e.principal?.id) parts.push(m.through({ name: partyName(e.actor) }));
  if ((e.repeat_count ?? 1) > 1) parts.push(m.times({ count: e.repeat_count ?? 1 }));
  return upper(joined(parts));
}

function changed(e: AuditEntry, field: string): string {
  const to = e.changes?.find((c) => c.field === field)?.to;
  return typeof to === "string" ? to : "";
}

/** The icon before the sentence: a lock for what was refused, else what it was about. */
export function iconOf(e: AuditEntry, names: Names): IconName {
  if (e.outcome === "denied") return "lock";
  if (e.outcome === "failed") return "warn";
  return own(ICONS, e.action.slice(0, e.action.indexOf("."))) ?? thingOf(e, names).kind?.[0] ?? "audit";
}

/** An action as the find box offers it: "Make a job". */
export function actionText(action: string): string {
  const phrase = own(WHOLE, action) ?? own(VERBS, action.slice(action.indexOf(".") + 1));
  const kind = own(KINDS, action.slice(0, action.indexOf(".")));
  if (!phrase) return upper(words(action));
  return upper(phrase[1]({ who: "", what: kind?.[1]() ?? m.something(), other: m.somebody() }));
}

/** The result in one word, over an open record. */
export function heading(e: Titled): string {
  if (isStart(e)) return m.started();
  if (e.outcome === "denied") return m.refused();
  return e.outcome === "failed" ? m.failed() : m.done();
}
