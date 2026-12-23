// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Projects pages' reads: the targets, one target, its deployments a page at a time, and one deployment. `person`
// names another person's row of a per-person target, for an admin.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { keys } from "#lib/query.ts";
import type { Deployment, Target, TargetItem } from "./model.ts";

const PAGE_SIZE = 50;

export type At = { ws: string; project: string; target: string; person?: string | undefined };
export type Drift = components["schemas"]["ProjectDrift"];
export type DeploymentDetail = components["schemas"]["ProjectDeploymentDetail"];
type TargetPage = { items: TargetItem[]; next_page_token?: string | null };
type DeploymentPage = { items: Deployment[]; next_page_token?: string | null };

const whose = (person: string | undefined) => (person ? { person } : {});
const under = ({ ws, project, target, person }: At) => keys.projectTarget(ws, project, target, person);

export const projectsQuery = (ws: string) => ({
  queryKey: keys.projects(ws),
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<TargetPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/projects", {
        params: {
          path: { ws },
          query: { page_size: PAGE_SIZE, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: TargetPage) => last.next_page_token ?? undefined,
});

export const targetQuery = (at: At) => ({
  queryKey: [...under(at), "one"] as const,
  queryFn: async (): Promise<Target> =>
    body(
      await api.GET("/api/v1/w/{ws}/projects/{project}/targets/{target}", {
        params: { path: { ws: at.ws, project: at.project, target: at.target }, query: whose(at.person) },
      }),
    ),
  retry: false,
});

/** What was changed outside the project since it was deployed. The server compares when it is asked, so an answer is old
    at once. */
export const driftQuery = (at: At) => ({
  queryKey: [...under(at), "drift"] as const,
  queryFn: async (): Promise<Drift> =>
    body(
      await api.GET("/api/v1/w/{ws}/projects/{project}/targets/{target}/drift", {
        params: { path: { ws: at.ws, project: at.project, target: at.target }, query: whose(at.person) },
      }),
    ),
  retry: false,
  staleTime: 0,
});

export const deploymentsQuery = (at: At) => ({
  queryKey: [...under(at), "deployments"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<DeploymentPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments", {
        params: {
          path: { ws: at.ws, project: at.project, target: at.target },
          query: {
            page_size: PAGE_SIZE,
            ...whose(at.person),
            ...(pageParam ? { page_token: pageParam } : {}),
          },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: DeploymentPage) => last.next_page_token ?? undefined,
});

export const deploymentQuery = (at: At, deployment: string) => ({
  queryKey: [...under(at), "deployment", deployment] as const,
  queryFn: async (): Promise<DeploymentDetail> =>
    body(
      await api.GET("/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}", {
        params: {
          path: { ws: at.ws, project: at.project, target: at.target, deployment },
          query: whose(at.person),
        },
      }),
    ),
  retry: false,
});

/** The files of a deployment, as the tar that was uploaded; a `410` once the server removed them. */
export async function bundleOf(at: At, deployment: string): Promise<Blob> {
  return body(
    await api.GET("/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}/bundle", {
      params: {
        path: { ws: at.ws, project: at.project, target: at.target, deployment },
        query: whose(at.person),
      },
      parseAs: "blob",
    }),
  );
}
