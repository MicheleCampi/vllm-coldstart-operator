#!/usr/bin/env bash
# Push artifacthub-repo.yml as the OCI artifact Artifact Hub reads (ADR-0032
# D3), then pull it back and compare. Usage: push-artifacthub-metadata.sh
# <registry/path/chart> [extra oras flags, e.g. --plain-http]
set -euo pipefail
cd "$(dirname "$0")/../.."
repo=$1; shift
oras push "$repo:artifacthub.io" "$@" \
  --config /dev/null:application/vnd.cncf.artifacthub.config.v1+yaml \
  artifacthub-repo.yml:application/vnd.cncf.artifacthub.repository-metadata.layer.v1.yaml
t=$(mktemp -d)
oras pull "$repo:artifacthub.io" "$@" -o "$t" > /dev/null
cmp "$t/artifacthub-repo.yml" artifacthub-repo.yml
echo "PASS $repo:artifacthub.io holds artifacthub-repo.yml"
