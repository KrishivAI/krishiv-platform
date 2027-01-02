// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A mail server that is set up; without these the stub answers 404, none.
import type { Overrides } from "./stubs";

export const MAIL = "/api/v1/org/mail";
export const MAIL_SERVER = {
  host: "smtp.example.com",
  port: 587,
  encryption: "starttls",
  username: "krishiv",
  has_password: true,
  from_address: "krishiv@example.com",
  from_name: "Acme data",
  version: 3,
  set_at: "2026-11-20T10:00:00Z",
};
export const mailSet = (): Overrides => ({ [`GET ${MAIL}`]: { json: MAIL_SERVER } });
