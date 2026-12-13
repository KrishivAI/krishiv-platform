{{/*
SPDX-License-Identifier: AGPL-3.0-only
Copyright 2026 Krishiv authors
*/}}

{{/*
The KrishivCompute CRD revision this chart needs (`krishiv.ai/crd-revision`). Kept equal to
`krishiv_platform_compute_kubernetes::crd::CRD_REVISION` by that crate's tests/chart.rs.
*/}}
{{- define "krishiv.crdRevision" -}}
1
{{- end }}

{{- define "krishiv.installId" -}}
{{- required "installId is required: this install's id, the value of every object's krishiv.ai/install label" .Values.installId -}}
{{- end }}

{{/*
The namespace of the member objects, Pods, Services, Secrets and ConfigMaps (computes.md, the `kubernetes` row). The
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
