#!/usr/bin/env bash
# Install pinned CLIs into /usr/local/bin, each checked by SHA-256 before it
# runs (ADR-0032). Usage:
#   install-tools.sh helm <version> <sha256>
#   install-tools.sh kind <version> <sha256>
# A Helm pin written as "unpinned" prints the checksum get.helm.sh publishes
# for that version and fails: the value is then reviewed and pinned in the
# workflow, never trusted on the fly.
set -euo pipefail
tool=$1 version=$2 sum=$3
retry() { local n=1 d=10; until "$@"; do [ $n -ge 4 ] && return 1; echo "retry $n/3 in ${d}s: $*" >&2; sleep $d; n=$((n+1)); d=$((d*2)); done; }
t=$(mktemp -d)
case $tool in
  helm)
    url=https://get.helm.sh/helm-$version-linux-amd64.tar.gz
    if [ "$sum" = unpinned ]; then
      retry curl -fsSL -o "$t/sum" "$url.sha256sum"
      echo "::error::helm $version is not pinned; get.helm.sh publishes: $(cat "$t/sum")"
      exit 1
    fi
    retry curl -fsSL -o "$t/helm.tgz" "$url"
    echo "$sum  $t/helm.tgz" | sha256sum -c - >/dev/null
    tar -xzf "$t/helm.tgz" -C "$t" linux-amd64/helm
    sudo install "$t/linux-amd64/helm" /usr/local/bin/helm
    ;;
  kind)
    retry curl -fsSL -o "$t/kind" "https://github.com/kubernetes-sigs/kind/releases/download/$version/kind-linux-amd64"
    echo "$sum  $t/kind" | sha256sum -c - >/dev/null
    sudo install "$t/kind" /usr/local/bin/kind
    ;;
  *) echo "unknown tool $tool" >&2; exit 2 ;;
esac
echo "$tool $version installed, SHA-256 $sum"
