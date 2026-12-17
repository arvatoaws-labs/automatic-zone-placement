#!/usr/bin/env bash
# Renders the Kyverno policies from the Helm chart and runs the Kyverno CLI tests.
#
# Usage: tests/kyverno/run.sh [mutatingpolicy|canary|clusterpolicy|all]
#   KYVERNO=/path/to/kyverno  Kyverno CLI binary (default: kyverno from PATH)
#
# Supported Kyverno versions:
#   mutatingpolicy  Kyverno CLI 1.19 and 1.20
#   canary          Kyverno CLI 1.19 and 1.20 (policy scoped with kyverno.objectSelector)
#   clusterpolicy   Kyverno CLI 1.19 only (1.20 no longer accepts legacy kyverno.io/v1 policies)
set -euo pipefail

cd "$(dirname "$0")/../.."
KYVERNO="${KYVERNO:-kyverno}"
SUITE="${1:-all}"
mkdir -p resources

kyverno_minor() {
  "$KYVERNO" version | sed -n 's/^Version: v\{0,1\}[0-9]*\.\([0-9]*\).*/\1/p'
}

run_mutatingpolicy() {
  helm template automatic-zone-placement helm/ -n kyverno \
    --set kyverno.envResolution.secrets.enabled=true \
    --show-only templates/kyverno_mutatingpolicy.yaml > resources/kyverno_mutatingpolicy.yaml
  "$KYVERNO" test tests/kyverno/mutatingpolicy
}

run_canary() {
  helm template azp-canary helm/ -n azp-canary \
    --set-string 'kyverno.objectSelector.matchLabels.automatic-zone-placement/canary=true' \
    --show-only templates/kyverno_mutatingpolicy.yaml > resources/kyverno_mutatingpolicy_canary.yaml
  "$KYVERNO" test tests/kyverno/canary
}

run_clusterpolicy() {
  if [ "$(kyverno_minor)" -ge 20 ]; then
    echo "Skipping legacy ClusterPolicy tests: Kyverno CLI >= 1.20 does not support kyverno.io/v1 policies"
    return 0
  fi
  helm template automatic-zone-placement helm/ -n kyverno \
    --set kyverno.policyType=ClusterPolicy \
    --show-only templates/kyverno_clusterpolicy.yaml > resources/kyverno_clusterpolicy.yaml
  "$KYVERNO" test tests/kyverno/clusterpolicy
}

case "$SUITE" in
  mutatingpolicy) run_mutatingpolicy ;;
  canary) run_canary ;;
  clusterpolicy) run_clusterpolicy ;;
  all) run_mutatingpolicy; run_canary; run_clusterpolicy ;;
  *) echo "unknown suite: $SUITE" >&2; exit 1 ;;
esac
