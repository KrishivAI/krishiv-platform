// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// People with somebody who asks for access.
import { ACCESS_REQUESTS_PAGE, ONE_WORKSPACE, type Overrides, PEOPLE, WORKSPACE } from "./stubs";

export const REQUESTS = `/api/v1/w/${WORKSPACE.id}/access-requests`;
/** Priya asks to read the dashboard Sales overview. */
export const asks = (): Overrides => {
  const page = (ACCESS_REQUESTS_PAGE[`GET ${REQUESTS}`] as { json: { items: { id: string; requester: object }[] } })
    .json;
  return {
    ...ONE_WORKSPACE,
    [`GET ${REQUESTS}`]: {
      json: {
        items: page.items
          .filter((r) => r.id === "arq_2")
          .map((r) => ({ ...r, requester: { kind: "person", id: PEOPLE.items[3]?.id, name: "Priya Shah" } })),
      },
    },
  };
};
