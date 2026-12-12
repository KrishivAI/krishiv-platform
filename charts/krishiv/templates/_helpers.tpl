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

{{- define "krishiv.labels" -}}
app.kubernetes.io/part-of: krishiv
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/instance: {{ .Release.Name }}
helm.sh/chart: {{ .Chart.Name }}-{{ .Chart.Version | replace "+" "_" }}
krishiv.ai/install: {{ include "krishiv.installId" . | quote }}
{{- end }}
