# Quickstart: a model answering through the operator, on your laptop

From nothing to a completion served by vLLM on CPU, with the operator
holding the pod out of the Service until the model is warm. No GPU and no
cloud account.

You need Docker (4 CPUs and 8 GB of memory available to it, x86_64), and on
your path [kind](https://kind.sigs.k8s.io/), `kubectl` and Helm 3.8 or
later (tested: 3.22 and 4.3). Versions tested together are in
[COMPATIBILITY.md](COMPATIBILITY.md).

<!-- quickstart:begin -->
```bash
kind create cluster --name vcso-quickstart
helm install vcso oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator \
  --version 0.24.0 --namespace vllm-system --create-namespace --wait
kubectl apply -f https://raw.githubusercontent.com/MicheleCampi/vllm-coldstart-operator/v0.24.0/deploy/examples/qwen-0-5b-cpu.yaml
kubectl wait vllmservice/qwen-0-5b-cpu --for=jsonpath='{.status.phase}'=Ready --timeout=15m
kubectl port-forward svc/qwen-0-5b-cpu 8000:8000 > /dev/null &
until curl -sf localhost:8000/health > /dev/null; do sleep 1; done
curl -sf localhost:8000/v1/completions -H 'Content-Type: application/json' \
  -d '{"model": "Qwen/Qwen2.5-0.5B-Instruct", "prompt": "Kubernetes is", "max_tokens": 32}'
```
<!-- quickstart:end -->

What happens:

1. The chart installs the operator and its three CRDs in `vllm-system`, and
   starts nothing else.
2. [`qwen-0-5b-cpu.yaml`](../deploy/examples/qwen-0-5b-cpu.yaml) asks for
   one replica of Qwen2.5-0.5B-Instruct on the vLLM CPU image (pinned by
   digest). The node pulls the image and vLLM downloads the model from
   Hugging Face: on a first run, most of the wait is these two downloads.
3. The operator keeps the pod out of the Service until a startup probe has
   sent a completion through the server (ADR-0002, ADR-0031): `Ready`
   means the first request does not pay the one-time costs.
4. The last command prints the completion as JSON.

How long it takes is measured in CI on every change to this page, the
chart or the example, by running the block above as written
([`quickstart.yml`](../.github/workflows/quickstart.yml)). On GitHub's
4-CPU runners, from `kind create cluster` to the completion: 135-166 s on
CPUs with AVX-512, 290 s on an AVX2-only CPU; the operator is running after
about 50 s ([evidence](evidence/distribution-2026-12-06.md)). Most of the
rest is the image and model downloads and the vLLM start, so a slower link
takes longer.

## Verify what you installed (optional)

The chart and the image are signed by the release workflow of this
repository (keyless, Sigstore) and carry SLSA build provenance. With
[cosign](https://docs.sigstore.dev/cosign/system_config/installation/) and
the [GitHub CLI](https://cli.github.com/):

<!-- verify:begin -->
```bash
cosign verify ghcr.io/michelecampi/charts/vllm-coldstart-operator:0.24.0 \
  --certificate-identity https://github.com/MicheleCampi/vllm-coldstart-operator/.github/workflows/release-image.yml@refs/tags/v0.24.0 \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com > /dev/null && echo "chart signature OK"
gh attestation verify oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator:0.24.0 \
  --repo MicheleCampi/vllm-coldstart-operator
gh attestation verify oci://ghcr.io/michelecampi/vllm-coldstart-operator:0.24.0 \
  --repo MicheleCampi/vllm-coldstart-operator
```
<!-- verify:end -->

The chart pins the operator image by digest, so the image the chart
installs is the one verified above:

```bash
helm show values oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator --version 0.24.0 | grep 'digest:'
```

## Clean up

```bash
kind delete cluster --name vcso-quickstart
```

## Next

- A GPU: [`qwen-7b.yaml`](../deploy/examples/qwen-7b.yaml) and
  [GPU-DEPLOYMENT.md](GPU-DEPLOYMENT.md).
- Warm the shape of your traffic: `spec.warmupRequests` (ADR-0031).
- Many nodes and spot capacity: `FleetService` (README).
- Upgrading: apply the new release's CRDs before `helm upgrade`
  (Helm does not update CRDs); each release's steps are in
  [CHANGELOG.md](../CHANGELOG.md).
