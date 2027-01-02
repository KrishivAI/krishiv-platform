// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Why an email was not sent, in words: the sentence, without its full stop, and what to do about it.
import * as m from "#lib/i18n/gen/mail.ts";

const SAID: Readonly<Record<string, readonly [() => string, () => string]>> = {
  unresolved: [m.unresolved, m.unresolvedDo],
  address_refused: [m.addressRefused, m.addressRefusedDo],
  connect: [m.connect, m.connectDo],
  tls: [m.tlsFailed, m.tlsFailedDo],
  sign_in: [m.signIn, m.signInDo],
  sender_refused: [m.senderRefused, m.senderRefusedDo],
  recipient_refused: [m.recipientRefused, m.recipientRefusedDo],
  message_refused: [m.messageRefused, m.messageRefusedDo],
  timeout: [m.timeout, m.timeoutDo],
  daily_limit: [m.dailyLimit, m.dailyLimitDo],
  settings_refused: [m.settingsRefused, m.settingsRefusedDo],
  settings_unreadable: [m.settingsUnreadable, m.settingsUnreadableDo],
};

/** A reason the console does not know is said as an answer it did not understand. */
export function reasonOf(reason: string | undefined): { what: string; todo: string } {
  const [what, todo] = (reason !== undefined && Object.hasOwn(SAID, reason) && SAID[reason]) || [
    m.protocol,
    m.protocolDo,
  ];
  return { what: what(), todo: todo() };
}

/** The email may have gone out all the same: never say that it was not sent. */
export const mayArrive = (reason: string | undefined): boolean => reason === "timeout";
