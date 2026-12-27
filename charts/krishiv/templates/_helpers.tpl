{{/*
SPDX-License-Identifier: AGPL-3.0-only
Copyright 2026 Krishiv AI
*/}}

{{/*
The KrishivCompute CRD revision this chart needs (`krishiv.ai/crd-revision`). Kept equal to
`krishiv_platform_compute_kubernetes::crd::CRD_REVISION` by that crate's tests/chart.rs.
*/}}
{{- define "krishiv.crdRevision" -}}
1
{{- end }}

{{/*
The KrishivCluster definition revision `platformd` writes for. Kept equal to
`krishiv_platform_compute_kubernetes::engine_cluster::CRD_REVISION` by that crate's tests/chart.rs.
*/}}
{{- define "krishiv.clusterCrdRevision" -}}
4
{{- end }}

{{- define "krishiv.installId" -}}
{{- required "installId is required: this install's id, the value of every object's krishiv.ai/install label" .Values.installId -}}
{{- end }}

{{/*
The namespace of the member objects, Pods, Services, Secrets and ConfigMaps (the `kubernetes` row). The
operator's and platformd's Roles live there, bound to their service accounts in the release namespace.
*/}}
{{- define "krishiv.computeNamespace" -}}
{{- required "computeNamespace is required: the namespace compute members run in" .Values.computeNamespace -}}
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

{{- define "krishiv.operatorImage" -}}
{{- include "krishiv.image" (dict "root" . "name" "operator" "override" .Values.operator.image) -}}
{{- end }}

{{- define "krishiv.collectorImage" -}}
{{- include "krishiv.image" (dict "root" . "name" "collector" "override" .Values.operator.collectorImage) -}}
{{- end }}

{{/*
The registry prefixes a member's image must start with, as a JSON (and so TOML) array of strings.
*/}}
{{- define "krishiv.imagePrefixes" -}}
{{- .Values.operator.imagePrefixes | default (list (printf "%s/" (trimSuffix "/" .Values.images.registry))) | toJson -}}
{{- end }}
