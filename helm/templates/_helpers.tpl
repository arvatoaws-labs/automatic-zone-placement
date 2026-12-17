{{/*
Expand the name of the chart.
*/}}
{{- define "automatic-zone-placement.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Create a default fully qualified app name.
We truncate at 63 chars because some Kubernetes name fields are limited to this (by the DNS naming spec).
If release name contains chart name it will be used as a full name.
*/}}
{{- define "automatic-zone-placement.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{/*
Create chart name and version as used by the chart label.
*/}}
{{- define "automatic-zone-placement.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Common labels
*/}}
{{- define "automatic-zone-placement.labels" -}}
helm.sh/chart: {{ include "automatic-zone-placement.chart" . }}
{{ include "automatic-zone-placement.selectorLabels" . }}
{{- if .Chart.AppVersion }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{/*
Selector labels
*/}}
{{- define "automatic-zone-placement.selectorLabels" -}}
app.kubernetes.io/name: {{ include "automatic-zone-placement.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{/*
Create the name of the service account to use
*/}}
{{- define "automatic-zone-placement.serviceAccountName" -}}
{{- if .Values.serviceAccount.create }}
{{- default (include "automatic-zone-placement.fullname" .) .Values.serviceAccount.name }}
{{- else }}
{{- default "default" .Values.serviceAccount.name }}
{{- end }}
{{- end }}

{{/*
Kyverno policy type to render: MutatingPolicy (Kyverno 1.19 and 1.20, default) or the
legacy ClusterPolicy (Kyverno 1.19 only).
*/}}
{{- define "automatic-zone-placement.kyvernoPolicyType" -}}
{{- $type := .Values.kyverno.policyType | default "MutatingPolicy" -}}
{{- if not (has $type (list "MutatingPolicy" "ClusterPolicy")) -}}
{{- fail (printf "kyverno.policyType must be MutatingPolicy or ClusterPolicy, got %q" $type) -}}
{{- end -}}
{{- $type -}}
{{- end }}

{{/*
Base URL of the lookup service used by the Kyverno policy.
*/}}
{{- define "automatic-zone-placement.serviceUrl" -}}
{{- if .Values.kyverno.serviceUrl -}}
{{- .Values.kyverno.serviceUrl | trimSuffix "/" -}}
{{- else -}}
{{- printf "http://%s.%s.svc:%v" (include "automatic-zone-placement.fullname" .) .Release.Namespace .Values.service.port -}}
{{- end -}}
{{- end }}

{{/*
Both Kyverno policies call /fqdn/<host> and /ip/<ip>, which exist since lookup service 2.0.0.
1.x images expect /<fqdn> and would answer every lookup with 404. Non-semver tags (latest, sha, ...)
are not checked.
*/}}
{{- define "automatic-zone-placement.checkImageCompatibility" -}}
{{- $tag := toString (.Values.image.tag | default .Chart.AppVersion) | trimPrefix "v" -}}
{{- if regexMatch "^[0-9]+\\.[0-9]+\\.[0-9]+" $tag -}}
{{- if not (semverCompare ">=2.0.0-0" $tag) -}}
{{- fail (printf "image.tag %q is not compatible with this chart: the Kyverno policy requires lookup service >= 2.0.0 (/fqdn/ and /ip/ endpoints). Use image.tag >= 2.0.0 or chart version 1.x." $tag) -}}
{{- end -}}
{{- end -}}
{{- end }}
