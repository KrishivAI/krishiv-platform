---
description: "The Helm charts in the repository: what they install today, what they cannot do yet, and the steps in order."
---

# Kubernetes

**This is a preview for testing, not a supported form.** A release does not ship the charts; you install them from a
checkout of the repository. For an install that you use, take the [Docker Compose form](deployment.md).

## What works and what does not

| Part | Today |
|---|---|
| `platformd`: console, API, health and metrics | Runs, as one Pod, with a PostgreSQL that you provide |
| The engine's operator, which runs the `KrishivCluster` object that `platformd` makes for each compute | You install it from the engine's repository |
| Computes made in the console | Run, once you set [`computes.*`](#computes). Tried by hand on a small `kind` cluster; no automatic test runs one |
| Members of each organization in a namespace and on nodes of its own | Yes, with [`computes.namespacePrefix`](#a-namespace-and-nodes-for-each-organization). You make the namespaces and the nodes |
| Managed tables and sample data | `storage.root` turns them on in `platformd`, with the sample data of its image, but a compute on Kubernetes does not reach them yet |
| Volumes | With an object store that you provide, in `storage.objectStore.*` |
| A reverse proxy's settings | No: the chart has no value for `KRISHIV_PUBLIC_TRUSTED_*` |
| More than one `platformd` | No: one replica, and an upgrade stops the old Pod before it starts the new one |

The chart has no value for further environment variables, so the limits marked "No" cannot be lifted from a values file.

## Before you start

- Kubernetes 1.33 or later, `kubectl` and Helm.
- A PostgreSQL server that the cluster can reach, and an administrator's login to it.
- An image of `platformd` that the cluster can pull. The chart asks for `<images.registry>/platformd`, with the chart's
  `appVersion` as the tag unless `images.tag` is set.
- A checkout of the engine's repository, for two of its charts, and an image of `krishiv-cluster-operator` that the
  cluster can pull. It must define revision 5 of `KrishivCluster` or later (`krishiv.ai/crd-revision` in
  `charts/krishiv-crds`); the `krishiv` chart refuses an older one.
- A network plugin that enforces NetworkPolicy. Without one, the chart's policy has no effect.

The commands below run in the root of the checkout, on the cluster of your current `kubectl` context.

## Install

1. **Make the namespaces.** The second one is for compute members and takes only restricted Pods:

   ```sh
   kubectl create namespace krishiv
   kubectl create namespace krishiv-computes
   kubectl label namespace krishiv-computes pod-security.kubernetes.io/enforce=restricted \
     pod-security.kubernetes.io/enforce-version=latest
   ```

2. **Prepare the database.** As the administrator, make a database `krishiv` and run
   `crates/krishiv-platform-store/src/bootstrap_roles.sql` in it. It makes the platform's roles without passwords. Give
   each of the five its own, and hand the database to the owner role:

   ```sql
   ALTER ROLE krishiv_platform_owner PASSWORD '...';
   ALTER ROLE krishiv_platform_app PASSWORD '...';
   ALTER ROLE krishiv_platform_xorg PASSWORD '...';
   ALTER ROLE krishiv_platform_position PASSWORD '...';
   ALTER ROLE krishiv_platform_housekeeping PASSWORD '...';
   ALTER DATABASE krishiv OWNER TO krishiv_platform_owner;
   ```

3. **Make the Secret with the five addresses.** Write each to a file of its own, in the form
   `postgres://krishiv_platform_app:PASSWORD@HOST:5432/krishiv`, then:

   ```sh
   kubectl -n krishiv create secret generic krishiv-database \
     --from-file=database_owner_url=owner \
     --from-file=database_app_url=app \
     --from-file=database_xorg_url=xorg \
     --from-file=database_position_url=position \
     --from-file=database_housekeeping_url=housekeeping
   ```

   Delete the files afterwards.

4. **Run the migration.** The chart does not do it. Save this as `migrate.yaml`, with your image:

   ```yaml
   apiVersion: batch/v1
   kind: Job
   metadata: {name: migrate}
   spec:
     backoffLimit: 0
     template:
       spec:
         restartPolicy: Never
         containers:
           - name: migrate
             image: REGISTRY/platformd:TAG
             args: [migrate]
             env:
               - {name: KRISHIV_DATABASE_OWNER_URL_FILE, value: /run/secrets/krishiv/database_owner_url}
             volumeMounts:
               - {name: database, mountPath: /run/secrets/krishiv, readOnly: true}
         volumes:
           - {name: database, secret: {secretName: krishiv-database}}
   ```

   ```sh
   kubectl -n krishiv apply -f migrate.yaml
   kubectl -n krishiv wait --for=condition=Complete job/migrate --timeout=120s
   ```

   If the wait runs out, `kubectl -n krishiv logs job/migrate` says why.

5. **Write the values of the engine's operator.** Without them no compute member starts. Save this as
   `engine-operator.yaml`:

   ```yaml
   # The members' network policy finds their Pods by the first label, Kueue by the second.
   copiedLabels:
     - krishiv.ai/member
     - kueue.x-k8s.io/queue-name
   # The sign-in settings that platformd gives a member. The operator refuses all others.
   allowedSettings:
     - krishiv.auth.clientCa
     - krishiv.auth.clientCertificates=optional
     - krishiv.auth.mtls.*
     - krishiv.auth.principals.*
     - krishiv.auth.roles.*
     - krishiv.auth.impersonation.*
     - krishiv.auth.failureThrottle.*
   ```

   With these settings, whoever may write a `KrishivCluster` in the compute namespace decides who signs in to it. The
   operator may also delete any Pod there. So give nobody else rights on that namespace, and run
   nothing else in it, not even the computes of a second Krishiv install.

6. **Install the charts**, the resource definition first. The definition of `KrishivCluster` and the operator for it
   come from the engine's repository; `ENGINE` is the path of its checkout and `ENGINE_TAG` the tag of the operator's
   image. The engine's operator goes into the compute namespace, because it runs only the objects of its own namespace:

   ```sh
   helm install krishiv-engine-crds ENGINE/charts/krishiv-crds -n krishiv --wait
   helm install krishiv-cluster-operator ENGINE/charts/krishiv-cluster-operator -n krishiv-computes --wait \
     -f engine-operator.yaml --set image.tag=ENGINE_TAG
   helm install krishiv charts/krishiv -n krishiv --wait \
     --set images.registry=REGISTRY --set images.tag=TAG \
     --set installId=my-install \
     --set platformd.consoleUrl=https://console.example.com \
     --set platformd.allowPlainHttpInCluster=true
   ```

`--wait` ends when `platformd` answers `/readyz`. The repository's CI runs these steps on a `kind` cluster; it does not
go through the first sign-in, it uses a stand-in for the engine's definition, and it leaves out the engine's operator.

## Computes

Computes are off until the chart knows which engine to run. Save this as `computes.yaml` and add `-f computes.yaml` to
the `helm install` or `helm upgrade` of `krishiv`:

```yaml
computes:
  image: REGISTRY/krishiv:VERSION@sha256:DIGEST
  engineVersion: VERSION
```

The image needs both its version and its digest. For an engine older than 0.4.0, add `engineMemberId: false`. Then ask
`platformd` whether it can run computes:

```sh
kubectl -n krishiv exec deployment/krishiv-platformd -- /usr/local/bin/platformd doctor
```

`computes.runtimeClass` names a RuntimeClass for the members' Pods, for example a sandboxed one. The cluster must have
it; the chart does not make it.

### A namespace and nodes for each organization

Without more settings, the members of all organizations share `computeNamespace` and the cluster's nodes. With
`computes.namespacePrefix`, each organization's members run in a namespace of its own and on nodes of its own. The
chart then uses `computeNamespace` only to check that no compute is left there:

```yaml
computes:
  namespacePrefix: krishiv-org-
  organizationNamespaces: []
```

`platformd` makes neither namespaces nor nodes. Until an organization has both, its computes do not start; they never
run somewhere else instead. For each organization:

1. **Find the name of its namespace.** Start a compute of the organization. `platformd` says in its log what is missing:
   `namespace krishiv-org-... does not exist`. The part after the prefix is the organization's id in base32, 26
   characters.

   ```sh
   kubectl -n krishiv logs deployment/krishiv-platformd | grep 'namespace krishiv-org-'
   ```

   The next steps need that id as a UUID, `ORG_ID`. This prints it, with the 26 characters in place of `ID`:

   ```sh
   python3 -c "import base64, uuid; print(uuid.UUID(bytes=base64.b32decode('ID'.upper() + '======')))"
   ```

2. **Give it a node that runs nothing yet**, with the organization's id in a label and a taint. The taint keeps
   new Pods away but does not remove those already there, so take a new node, or drain it first:

   ```sh
   kubectl taint node NODE krishiv.ai/org=ORG_ID:NoSchedule
   kubectl label node NODE krishiv.node-restriction.kubernetes.io/org=ORG_ID
   ```

   With the API server's `NodeRestriction` admission plugin, a node cannot change this label on itself.

3. **Make the namespace, and an engine's operator in it.** The operator runs on the cluster's other nodes:

   ```sh
   kubectl create namespace NAMESPACE
   kubectl label namespace NAMESPACE pod-security.kubernetes.io/enforce=restricted \
     pod-security.kubernetes.io/enforce-version=latest
   helm install krishiv-cluster-operator ENGINE/charts/krishiv-cluster-operator -n NAMESPACE --wait \
     -f engine-operator.yaml --set image.tag=ENGINE_TAG
   ```

4. **Add the namespace to `computes.organizationNamespaces`** and run `helm upgrade` for `krishiv`. The chart gives
   `platformd` its rights there and adds the network policies that close the namespace: `platformd` may connect to the
   members, and nobody to anything else in it, the engine's operator included.

5. **Label the namespace last.** The labels tell `platformd` that the namespace is ready:

   ```sh
   kubectl label namespace NAMESPACE krishiv.ai/org=ORG_ID krishiv.ai/install=INSTALL_ID
   ```

   `INSTALL_ID` is not the chart's `installId`. While that label is missing, `platformd` logs it with its
   value: `namespace krishiv-org-... does not have the label krishiv.ai/install=...`.

   Do not label a namespace before step 4. `platformd` looks through every organization's namespace with the install's
   label, and one where it has no rights stops it from cleaning up members in all of them.

The next start of the compute finds the namespace. A start that ran out of time is tried again.

`platformd` goes on checking. It stops and removes a member that no longer has its organization's label or node selector.
If only the labels of the namespace change, its members run on, but they get no new keys or tokens until the labels are
back. They can still be stopped.

**To remove an organization's namespace:**

1. Stop its computes.
2. Delete the namespace. To keep it, take its label off instead:
   `kubectl label namespace NAMESPACE krishiv.ai/install-`.
3. Take its name off `computes.organizationNamespaces` and run `helm upgrade`.

Keep this order. Once the name is off the list, `platformd` has no rights in the namespace, and one that still has the
label stops it from cleaning up members in all of them. The network policies stay in a namespace that you keep;
[delete them](#upgrade-and-uninstall) if you use it for something else.

Stop every compute before you turn this on or off, or change the prefix: `platformd` looks for members only where the
current settings put them.

`helm upgrade` refuses to take `platformd`'s rights out of a namespace that still has a compute, and to turn this on
while `computeNamespace` has one. If the computes in `computeNamespace` are another install's, set it to an empty string.
Tools that render the chart with `helm template` skip these checks. Whoever runs `helm upgrade` must be allowed to list
the RoleBindings of the whole cluster, which the checks read.

If your `platformd` has a compute backend of its own, set the prefix without `computes.image`. The chart then adds the
rights and the network policies, and leaves the built-in backend off.

## What you must close yourself

- **`platformd` speaks plain HTTP inside the cluster**, on 8470 (console and API) and 8471 (health and metrics).
  `platformd.allowPlainHttpInCluster=true` says that you accept this. Put TLS in front of the Service, and add a
  NetworkPolicy that admits only your proxy to 8470 and only your monitoring to 8471.
- **Behind the proxy all callers share one address**, so they share one
  [sign-in limit](../reference/reverse-proxy.md#why-sign-in-needs-this).
- The chart's own policies cover compute members, and with `computes.namespacePrefix` everything else in the
  organizations' namespaces: `platformd` alone may connect to members, and nobody to the rest. **What a member connects
  to is not limited.** It can reach every other address that the cluster's network lets it reach, so close what it must
  not reach, such as your other services, on their side or with an egress policy of your own.

## Values

| Value | Default | Meaning |
|---|---|---|
| `installId` | none, required | The name of this install |
| `computeNamespace` | `krishiv-computes` | Where members run. With `computes.namespacePrefix`, only checked for computes left there |
| `computes.image`, `.engineVersion` | none: no computes | The engine's image, `<image>:<version>@sha256:<digest>`, and its version |
| `computes.engineMemberId` | `true` | Whether that engine checks the member's own id (0.4.0 or later) |
| `computes.runtimeClass` | none | The RuntimeClass of the members' Pods |
| `computes.ephemeralBytes` | 20 GiB | A member's temporary disk space, in bytes, in quotes |
| `computes.queue` | none | A Kueue LocalQueue in the members' namespace |
| `computes.namespacePrefix` | none | Turns on a namespace and nodes for each organization. At most 37 characters, the last one a `-` |
| `computes.organizationNamespaces` | empty | Those namespaces, by name. When a name goes, `platformd`'s rights there go and the network policies stay |
| `storage.root` | none: no managed tables | Where managed tables are kept. Also turns on the sample data, which an image of your own must have in `/usr/share/krishiv/samples` |
| `storage.objectStore.url`, `.bucket`, `.credentialsSecret` | none, none, `krishiv-object-store` | An object store. The Secret holds the store's key under `object_store` |
| `images.registry`, `images.tag` | `ghcr.io/krishivai`, the chart's `appVersion` | Where the `platformd` image comes from |
| `platformd.databaseSecret` | `krishiv-database` | The Secret of step 3 |
| `platformd.consoleUrl` | none, required | The address people open in the browser |
| `platformd.allowPlainHttpInCluster` | `false` | Must be `true` to install |
| `platformd.persistence.size`, `.storageClassName` | `1Gi`, the cluster's default | The volume for the platform's keys |

`charts/krishiv/values.yaml` has the rest. To limit the images and versions of computes, set these values of the
engine's operator, in `engine-operator.yaml`:

| Value | Default | Meaning |
|---|---|---|
| `allowedImages` | empty: every image | What a compute's image may start with. The engine's `serverImageRepository` is always allowed |
| `lowestVersion` | empty: every version | The oldest engine a compute may use |

## Refused computes

The engine's operator does not start a `KrishivCluster` that it refuses, and the compute ends at its start. The reason
is on the object's `Ready` condition:

| Reason | Meaning |
|---|---|
| `ImageNotAllowed` | The image matches no entry of `allowedImages` |
| `VersionNotSupported` | The engine's version is older than `lowestVersion`, or not of the form `X.Y.Z` |
| `InvalidSpec` | The object has a setting that `allowedSettings` does not name, or another value the operator does not take |
| `NameNotAllowed` | The operator's `bindNames` is on, and the object names a Secret or ConfigMap that it does not allow |

```sh
kubectl -n krishiv-computes get krishivclusters -o yaml
```

With a namespace for each organization, look in the organization's namespace.

## Upgrade and uninstall

- **Upgrade:** run the new version's migration (step 4, after deleting the old Job), then upgrade
  `krishiv-engine-crds`, then the engine's operator with the same `engine-operator.yaml`, then `krishiv`. A migration
  takes only a database of the minor version before it. The `krishiv` chart refuses to install over a resource
  definition that is missing or too old.
- **Upgrade from a version that made `KrishivCompute` objects for computes:** stop every compute in the console before
  the upgrade, and start them again after it. The new `platformd` has no rights on those objects, so it could not stop
  a member that still runs. List what is left, and delete the objects of stopped computes:

  ```sh
  kubectl -n krishiv-computes get krishivcomputes -l krishiv.ai/compute
  ```

  The `krishiv` chart refuses the upgrade while the compute namespace has such an object. Delete the `KrishivCompute`
  objects that you made yourself before the upgrade too, while the old operator still runs: this version has no operator
  for them. After the upgrade, remove the old chart of definitions with `helm uninstall krishiv-crds -n krishiv`. The
  definition itself stays in the cluster. When no install in the cluster uses it any more, delete it, which also
  deletes every object of its kind that is left: `kubectl delete crd krishivcomputes.compute.krishiv.ai`.

  Such an install has no engine's operator yet. Write `engine-operator.yaml` (step 5), and after the chart of
  definitions, before `krishiv`, install the operator with the command of step 6. Without the operator, or without
  those values, no compute starts after the upgrade.
- **Uninstall:** stop every compute first. `helm uninstall` does not check that, and it takes `platformd`'s rights away,
  so nothing would stop a member that still runs. The network policies `krishiv-members` and `krishiv-closed` stay in
  the members' namespaces, so that such a member is not open to everyone. When the namespace has no members left, delete
  them:

  ```sh
  kubectl -n NAMESPACE delete networkpolicy krishiv-members krishiv-closed --ignore-not-found
  ```

  The volume `krishiv-platformd-data` and the resource definition stay. The volume holds the keys that
  belong to this database. `platformd` does not start over the same database without them, so keep both or delete both.
