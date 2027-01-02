// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's mail server as the server has it.
import type { components } from "#lib/api/schema.gen.ts";
import { api, ApiError, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

export type MailServer = components["schemas"]["MailServer"];
export type EmailResult = components["schemas"]["EmailResult"];

export const MAIL_EVENTS = ["org_mail.set", "org_mail.delete", "org_mail.test"];

/** `null`: none is set up, which the server answers with a 404. */
export const mailQuery = () => ({
  queryKey: keys.mail(),
  queryFn: async (): Promise<MailServer | null> => {
    try {
      return body(await api.GET("/api/v1/org/mail"));
    } catch (error) {
      if (error instanceof ApiError && error.status === 404) return null;
      throw error;
    }
  },
});
