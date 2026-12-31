{{/*
SPDX-License-Identifier: AGPL-3.0-only
Copyright 2026 Krishiv AI
*/}}

{{/*
The KrishivCluster definition revision `platformd` writes for. Kept equal to
`krishiv_platform_compute_kubernetes::engine_cluster::CRD_REVISION` by that crate's tests/chart.rs.
*/}}
{{- define "krishiv.clusterCrdRevision" -}}
5
{{- end }}

{{- define "krishiv.installId" -}}
{{- required "installId is required: this install's id, the value of every object's krishiv.ai/install label" .Values.installId -}}
{{- end }}

{{/*
The namespace of the member objects, Pods, Services, Secrets and ConfigMaps (the `kubernetes` row). platformd's
Role lives there, bound to its service account in the release namespace.
*/}}
{{- define "krishiv.computeNamespace" -}}
{{- required "computeNamespace is required: the namespace compute members run in" .Values.computeNamespace -}}
{{- end }}

{{/*
The namespaces members run in, as a JSON list: the one of `computeNamespace`, or with `computes.namespacePrefix` those of
`computes.organizationNamespaces`. `computes` may be missing: `helm upgrade --reuse-values` keeps an older chart's values.
*/}}
{{- define "krishiv.memberNamespaces" -}}
{{- $computes := .Values.computes | default dict -}}
{{- if $computes.namespacePrefix -}}
{{- range $computes.organizationNamespaces -}}
{{- if not (hasPrefix $computes.namespacePrefix .) -}}
{{- fail (printf "computes.organizationNamespaces: %s does not begin with computes.namespacePrefix (%s)" . $computes.namespacePrefix) -}}
{{- end -}}
{{- end -}}
{{- $computes.organizationNamespaces | default list | toJson -}}
{{- else -}}
{{- if $computes.organizationNamespaces -}}
{{- fail "computes.organizationNamespaces needs computes.namespacePrefix" -}}
{{- end -}}
{{- list (include "krishiv.computeNamespace" .) | toJson -}}
{{- end -}}
{{- end }}

{{- define "krishiv.labels" -}}
app.kubernetes.io/part-of: krishiv
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/instance: {{ .Release.Name }}
helm.sh/chart: {{ .Chart.Name }}-{{ .Chart.Version | replace "+" "_" }}
krishiv.ai/install: {{ include "krishiv.installId" . | quote }}
{{- end }}

{{/*
One image of the release: `<images.registry>/<name>:<images.tag, or the chart's appVersion>`, or `override` when it is
set. Called with a dict of `root` (the chart's top scope), `name` and `override`.
*/}}
{{- define "krishiv.image" -}}
{{- if .override -}}
{{- .override -}}
{{- else -}}
{{- $registry := required "images.registry is required: where the release's images are" .root.Values.images.registry -}}
{{- printf "%s/%s:%s" (trimSuffix "/" $registry) .name (.root.Values.images.tag | default .root.Chart.AppVersion | toString) -}}
{{- end -}}
{{- end }}

{{- define "krishiv.platformdImage" -}}
{{- include "krishiv.image" (dict "root" . "name" "platformd" "override" .Values.platformd.image) -}}
{{- end }}

{{/*
The annotations of what the chart puts in an organization's namespace: it stays when the name leaves the list, or the
release goes. Without it the members that still run there would be open to everyone, and `platformd` could not stop
them. Helm takes it back when the name returns.
*/}}
{{- define "krishiv.memberNamespaceAnnotations" -}}
{{- if (.Values.computes | default dict).namespacePrefix }}
  annotations:
    helm.sh/resource-policy: keep
{{- end }}
{{- end }}
