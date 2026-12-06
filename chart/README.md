# vllm-coldstart-operator

A Kubernetes operator for vLLM that treats cold start as part of the
lifecycle: a serving pod joins its Service only after a startup probe has
sent completions through the model, so the first client request does not
pay the server's one-time costs. It also places a model across nodes by
warmth and moves replicas off a node that receives a spot preemption notice.

Source, design decisions (ADRs) and measured results:
[github.com/MicheleCampi/vllm-coldstart-operator](https://github.com/MicheleCampi/vllm-coldstart-operator).

## Install

```bash
helm install vcso oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator \
  --version 0.23.0 --namespace vllm-system --create-namespace
```

The chart installs the operator (one pod, cluster-wide RBAC) and three CRDs:
`VllmService`, `FleetService` and `NodeState`. It starts no workload.

To serve a small model on CPU, no GPU needed, follow the
[quickstart](https://github.com/MicheleCampi/vllm-coldstart-operator/blob/main/docs/QUICKSTART.md).
CI runs that page's commands as written on every change to it.

## Verify

The chart and the operator image are signed by this repository's release
workflow (cosign keyless) and carry SLSA build provenance. The chart pins
the image by digest.

```bash
cosign verify ghcr.io/michelecampi/charts/vllm-coldstart-operator:0.23.0 \
  --certificate-identity https://github.com/MicheleCampi/vllm-coldstart-operator/.github/workflows/release-image.yml@refs/tags/v0.23.0 \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
gh attestation verify oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator:0.23.0 \
  --repo MicheleCampi/vllm-coldstart-operator
```

## Compatibility

Tested Kubernetes, Helm and vLLM versions are in
[COMPATIBILITY.md](https://github.com/MicheleCampi/vllm-coldstart-operator/blob/main/docs/COMPATIBILITY.md).
`kubeVersion` is `>=1.34.0-0`.

## Upgrade

Helm does not update CRDs. Before `helm upgrade`, apply the CRDs of the new
release:

```bash
kubectl apply --server-side --force-conflicts \
  -f https://raw.githubusercontent.com/MicheleCampi/vllm-coldstart-operator/v0.23.0/chart/crds/crd.yaml
```

Each release's steps are under "Upgrading" in the
[CHANGELOG](https://github.com/MicheleCampi/vllm-coldstart-operator/blob/main/CHANGELOG.md).

## Values

| Key | Default | Description |
|---|---|---|
| `image.repository` | `ghcr.io/michelecampi/vllm-coldstart-operator` | Operator image |
| `image.tag` | chart `appVersion` | |
| `image.digest` | the release's digest | Set in the published chart; empty in git |
| `image.spec` | `""` | Full image reference, overrides the three above |
| `replicaCount` | `1` | At most 1: no leader election |
| `nodeSelector`, `tolerations`, `affinity` | empty | Scheduling of the operator pod |
| `resources` | 10m / 32Mi requests, 500m / 128Mi limits | |
| `serviceAccount.create`, `serviceAccount.name` | `true`, generated | |
| `rbac.create` | `true` | ClusterRole and binding (the operator watches all namespaces) |
| `example.enabled` | `false` | Install a GPU-less placeholder `VllmService` |
| `logLevel` | `info,kube=warn` | `RUST_LOG` |
| `reporter.enabled` | `false` | Per-node signal reporter DaemonSet (writes `NodeState`) |
| `networkPolicy.enabled` | `true` | Per-service NetworkPolicy: only labelled clients and `metricsNamespace` reach port 8000 |
| `networkPolicy.metricsNamespace` | `monitoring` | |
| `networkPolicy.extraIngressNamespaces` | `[]` | e.g. a gateway's namespace |

`values.schema.json` rejects unknown keys and out-of-range values at install.

## License

Apache-2.0
