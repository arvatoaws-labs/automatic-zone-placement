#!/bin/bash
# Runs the Python based tests (HTTP contract tests against the Rust service, JMESPath tests).
set -euo pipefail
pip install -q -r requirements-test.txt
cargo build --release --locked
AZP_SERVICE_CMD="$PWD/target/release/automatic-zone-placement" pytest -q "$@"
