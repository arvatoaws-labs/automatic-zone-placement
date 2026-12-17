# Testing a new version next to a running installation

How to test the new `MutatingPolicy` (and `host-from-env`) in a cluster that runs an existing
installation with the legacy `ClusterPolicy`, **without affecting running workloads**.

Works on **Kyverno 1.19**. On Kyverno older than 1.19 the `MutatingPolicy` cannot be installed. Use a
separate test cluster instead (see the end of this document).

## Why this cannot affect running workloads

| Risk | How it is avoided |
|---|---|
| Existing release is changed | The canary is a **separate Helm release in its own namespace**. The existing release, its lookup service and its `ClusterPolicy` are not touched (no `helm upgrade` of the existing release). |
| New policy mutates other Pods | `kyverno.namespaceSelector` **and** `kyverno.objectSelector` limit the policy to labelled Pods in labelled namespaces. Kyverno copies both selectors and the policy's `matchConditions` into its webhook entry. The **API server** evaluates them, so other Pods are never sent to Kyverno for this policy. |
| Old and new policy both mutate the same Pod | Canary Pods only use the new `automatic-zone-placement/host-from-env` annotation. The legacy `ClusterPolicy` only matches `automatic-zone-placement/fqdn` and `automatic-zone-placement/ip`, so it ignores them. |
| Pod creation blocked or slowed down | `failurePolicy: Ignore` and `webhookTimeoutSeconds: 2`, and only for canary Pods. If anything fails, the Pod is created without zone placement. |
| Extra permissions for Kyverno | Additive only. Start with Secrets disabled (Kyverno can already read ConfigMaps). Later allow exactly one test Secret via `resourceNames`. |
| New image needed | No. The policy only uses the `/fqdn/` and `/ip/` endpoints, which exist since lookup service `2.0.0`. The canary runs its own lookup service with the same image as the existing 2.x release. |
| Rollback | `helm uninstall` removes the policy, its webhook entry, the ClusterRole and the canary lookup service. |

## 0. Preflight (read-only)

Always pass the context explicitly. Never rely on the current context.

```bash
CTX=<non-prod-or-target-context>
OLD_RELEASE=automatic-zone-placement   # existing release
OLD_NS=kyverno                         # namespace of the existing release

# Kyverno version: must be 1.19.x, and the CRD must list v1
kubectl --context $CTX -n kyverno get deploy -o jsonpath='{range .items[*]}{.metadata.name}{"  "}{.spec.template.spec.containers[0].image}{"\n"}{end}'
kubectl --context $CTX get crd mutatingpolicies.policies.kyverno.io -o jsonpath='{.spec.versions[*].name}{"\n"}'

# HTTP allow/blocklist of the admission controller (if --httpAllowlist is set, add the canary service URL)
kubectl --context $CTX -n kyverno get deploy kyverno-admission-controller -o yaml | grep -i -E 'httpAllowlist|httpBlocklist|FLAG_HTTP'

# Version of the existing release (must be 2.x)
helm --kube-context $CTX -n $OLD_NS list --filter "^$OLD_RELEASE\$"
kubectl --context $CTX -n $OLD_NS get deploy -l app.kubernetes.io/instance=$OLD_RELEASE -o jsonpath='{.items[*].spec.template.spec.containers[0].image}{"\n"}'

# Values of the existing release (subnets, image repository, ...)
helm --kube-context $CTX -n $OLD_NS get values $OLD_RELEASE -o yaml > /tmp/azp-old-values.yaml

# Snapshot of the existing policy, used to show it is unchanged afterwards
kubectl --context $CTX get clusterpolicy -o yaml > /tmp/azp-clusterpolicies-before.yaml
```

## 1. Validate on the server without creating anything

The server-side dry run validates against the cluster's CRDs and Kyverno's policy validation webhook,
which compiles the CEL expressions:

```bash
cat > /tmp/azp-canary-values.yaml <<'EOF'
# never reuse the resource names of the existing release
nameOverride: ""
fullnameOverride: ""
serviceMonitor:
  enabled: false
kyverno:
  policyType: MutatingPolicy
  namespaceSelector:
    matchLabels:
      automatic-zone-placement/canary: "true"
  objectSelector:
    matchLabels:
      automatic-zone-placement/canary: "true"
  envResolution:
    secrets:
      enabled: false
replicaCount: 1
podDisruptionBudget:
  enabled: false
EOF

helm template azp-canary ./helm -n azp-canary \
  -f /tmp/azp-old-values.yaml -f /tmp/azp-canary-values.yaml \
  | kubectl --context $CTX apply --dry-run=server -f -
```

`-f /tmp/azp-old-values.yaml` reuses the subnets and image settings of the existing release. If it pins no
`image.tag`, the chart default (`2.0.0`) is used. The canary values come last and reset
`fullnameOverride` / `nameOverride`, so all resources get the `azp-canary-` prefix.

## 2. Install the canary

```bash
helm --kube-context $CTX install azp-canary ./helm -n azp-canary --create-namespace \
  -f /tmp/azp-old-values.yaml -f /tmp/azp-canary-values.yaml

kubectl --context $CTX -n azp-canary rollout status deploy/azp-canary-automatic-zone-placement
kubectl --context $CTX get mutatingpolicy azp-canary-automatic-zone-placement -o jsonpath='{.status}{"\n"}'
```

Check that the webhook entry for the new policy carries the selectors, so the API server does the filtering:

```bash
kubectl --context $CTX get mutatingwebhookconfigurations -o json | jq '
  .items[].webhooks[]
  | select(.clientConfig.service.path // "" | contains("azp-canary"))
  | {name, failurePolicy, timeoutSeconds, namespaceSelector, objectSelector, matchConditions: [.matchConditions[]?.name]}'
```

Expected: `failurePolicy: Ignore`, `timeoutSeconds: 2`, both selectors with
`automatic-zone-placement/canary: "true"`. The legacy `ClusterPolicy` is unchanged:

```bash
kubectl --context $CTX get clusterpolicy -o yaml | diff <(grep -v -E 'resourceVersion|generation|lastTransitionTime|managedFields' /tmp/azp-clusterpolicies-before.yaml) <(grep -v -E 'resourceVersion|generation|lastTransitionTime|managedFields' -) && echo "unchanged"
```

## 3. Test Pods

```bash
DB_HOST=<your-rds-endpoint>   # FQDN of a database in one of your subnets

kubectl --context $CTX create ns azp-canary-demo
kubectl --context $CTX label ns azp-canary-demo automatic-zone-placement/canary=true
kubectl --context $CTX -n azp-canary-demo create configmap azp-canary-db --from-literal=host="$DB_HOST:5432"

kubectl --context $CTX -n azp-canary-demo apply -f - <<EOF
# literal value with a connection string
apiVersion: v1
kind: Pod
metadata:
  name: env-value
  labels: {automatic-zone-placement/canary: "true"}
  annotations: {automatic-zone-placement/host-from-env: DATABASE_URL}
spec:
  containers:
    - name: app
      image: busybox
      command: ["sleep", "3600"]
      env:
        - name: DATABASE_URL
          value: postgres://app:secret@$DB_HOST:5432/app
---
# value from a ConfigMap
apiVersion: v1
kind: Pod
metadata:
  name: env-configmap
  labels: {automatic-zone-placement/canary: "true"}
  annotations: {automatic-zone-placement/host-from-env: DB_HOST}
spec:
  containers:
    - name: app
      image: busybox
      command: ["sleep", "3600"]
      env:
        - name: DB_HOST
          valueFrom:
            configMapKeyRef: {name: azp-canary-db, key: host}
---
# negative test: no canary label -> must NOT be mutated
apiVersion: v1
kind: Pod
metadata:
  name: not-canary
  annotations: {automatic-zone-placement/host-from-env: DB_HOST}
spec:
  containers:
    - name: app
      image: busybox
      command: ["sleep", "3600"]
      env:
        - name: DB_HOST
          value: $DB_HOST
EOF

for p in env-value env-configmap not-canary; do
  echo "$p: $(kubectl --context $CTX -n azp-canary-demo get pod $p -o jsonpath='{.spec.affinity.nodeAffinity}')"
done
```

Expected: `env-value` and `env-configmap` get a `topology.kubernetes.io/zone` preference, `not-canary`
has no affinity.

### Optional: Secrets

Allow exactly one test Secret and repeat with `secretKeyRef`:

```bash
helm --kube-context $CTX -n azp-canary upgrade azp-canary ./helm \
  -f /tmp/azp-old-values.yaml -f /tmp/azp-canary-values.yaml \
  --set kyverno.envResolution.secrets.enabled=true \
  --set 'kyverno.envResolution.secrets.resourceNames={azp-canary-db}'

kubectl --context $CTX -n azp-canary-demo create secret generic azp-canary-db \
  --from-literal=url="postgres://app:secret@$DB_HOST:5432/app"
kubectl --context $CTX -n azp-canary-demo apply -f - <<'EOF'
apiVersion: v1
kind: Pod
metadata:
  name: env-secret
  labels: {automatic-zone-placement/canary: "true"}
  annotations: {automatic-zone-placement/host-from-env: DATABASE_URL}
spec:
  containers:
    - name: app
      image: busybox
      command: ["sleep", "3600"]
      env:
        - name: DATABASE_URL
          valueFrom:
            secretKeyRef: {name: azp-canary-db, key: url}
EOF
kubectl --context $CTX -n azp-canary-demo get pod env-secret -o jsonpath='{.spec.affinity.nodeAffinity}{"\n"}'
```

The ClusterRole uses `resourceNames`, so Kyverno can read this Secret name only. That applies in every
namespace, but no other Secret.

### Troubleshooting

```bash
# Does the canary lookup service find the zone?
kubectl --context $CTX -n azp-canary run curl --rm -it --image=curlimages/curl --restart=Never -- \
  curl -s http://azp-canary-automatic-zone-placement.azp-canary.svc/fqdn/$DB_HOST

# Kyverno errors (HTTP allowlist/blocklist, "forbidden" on secrets, timeouts)
kubectl --context $CTX -n kyverno logs deploy/kyverno-admission-controller --since=10m \
  | grep -i -E 'azp-canary|forbidden|blocked|timeout'
```

## 4. Clean up

```bash
kubectl --context $CTX delete ns azp-canary-demo
helm --kube-context $CTX -n azp-canary uninstall azp-canary
kubectl --context $CTX delete ns azp-canary
```

## 5. Switching the existing release afterwards

Do this on Kyverno 1.19, before upgrading Kyverno to 1.20.

`helm upgrade` of the existing release replaces its `ClusterPolicy` with the `MutatingPolicy` in one
step. Pods created during the switch are admitted (`failurePolicy: Ignore`), but may not get a zone
preference. Pods that already run are never changed.

Requires an existing release on 2.x. The 1.x API (annotation `automatic-zone-placement`, lookup URL
`/<fqdn>`) is not supported. The chart refuses to render with an `image.tag` below `2.0.0`.

To make the switch gradual, first upgrade with a `namespaceSelector` for a few namespaces, then remove it.
Keep in mind that Pods outside the selected namespaces get no zone placement during that phase, because
the old `ClusterPolicy` is already gone.

## Kyverno older than 1.19 / testing Kyverno 1.20

Use a throwaway cluster with its own kubeconfig, for example kind:

```bash
export KUBECONFIG=/tmp/kind-azp
kind create cluster --name azp
helm repo add kyverno https://kyverno.github.io/kyverno && helm repo update
helm search repo kyverno/kyverno --versions | grep -E '1\.(19|20)\.'
helm install kyverno kyverno/kyverno -n kyverno --create-namespace --version <chart-version> --wait
helm install azp ./helm -n kyverno --set kyverno.envResolution.secrets.enabled=true
```

Then use the test Pods from step 3 (without the selectors, the canary labels are not needed).
