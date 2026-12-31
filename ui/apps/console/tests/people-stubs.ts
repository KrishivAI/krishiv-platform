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

/** Priya asks to read a table, and says why; the caller can open what holds it. */
export const asksTable = (): Overrides => {
  const { json } = asks()[`GET ${REQUESTS}`] as { json: { items: object[] } };
  const lookup = `GET /api/v1/w/${WORKSPACE.id}/lookup`;
  const held = (id: string, kind: string, full_name: string) => ({ json: { items: [{ id, kind, full_name }] } });
  return {
    ...ONE_WORKSPACE,
    [`GET ${REQUESTS}`]: {
      json: {
        items: json.items.map((r) => ({
          ...r,
          object: "table/tbl_trades",
          name: "main.market.trades",
          message: "I am building the daily report for the desk.",
        })),
      },
    },
    [`${lookup}?name=main.market&kind=schema`]: held("sch_market", "schema", "main.market"),
    [`${lookup}?name=main`]: held("cat_main", "catalog", "main"),
    [`GET /api/v1/w/${WORKSPACE.id}/grants`]: { json: { items: [] } },
    [`POST /api/v1/w/${WORKSPACE.id}/access:explain`]: { json: { allowed: true, chain: [] } },
  };
};
