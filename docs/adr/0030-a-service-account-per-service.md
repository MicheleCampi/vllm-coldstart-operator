# ADR-0030: A ServiceAccount per service, for a cloud identity bound to one model

Status: Accepted; unit-tested; name checked by the API server in CI (e2e
job); first use in eks-llm-inference-platform (model weights from S3 through
EKS Pod Identity)
Date: 2026-12-05

## Context

eks-llm-inference-platform reads model weights from an S3 bucket of the
account (live A-028, finding F2; fixed and shown live in A-030 on
2026-12-05): vLLM streams them with the Run:ai Model Streamer, which takes
its AWS credentials from EKS Pod Identity. Pod Identity binds an IAM role to
a ServiceAccount. The operator writes no `serviceAccountName`, so its pods
run as the namespace's `default` account, and the platform had to bind the
read role to `inference-test/default`: every pod in that namespace, the game
day probe included, could read the weights. That is not least privilege,
and A-030 recorded it as non-standard.

## Facts that constrain the design

1. EKS Pod Identity, IRSA and GKE Workload Identity all bind a cloud role
   to a namespace and a ServiceAccount name; the pod picks it by
   `spec.serviceAccountName`.
2. The account carries platform-owned settings: role annotations (IRSA,
   Workload Identity), an association made outside Kubernetes (Pod
   Identity), image pull secrets, `automountServiceAccountToken`.
3. A pod that names a missing account is not created; the ReplicaSet
   reports why.
4. Changing a Deployment's pod template rolls every pod.

## Decision

1. **`spec.serviceAccountName`**, optional, copied to the pod template of
   every pod of the service (serving and placeholder): the identity belongs
   to the service, not to its state.
2. **The operator references the account and does not create it.** It
   would otherwise own the platform's annotations and bindings, and a
   deletion of the service would delete an identity other tooling refers
   to. KServe (`serviceAccountName` on the predictor) and Knative do the
   same.
3. **The API server checks the name** (CRD: DNS subdomain, 1-253
   characters), so a typo is refused at apply time instead of a ReplicaSet
   that creates nothing.
4. **Unset keeps today's behaviour**: no field in the pod template, so an
   upgrade rolls no pod. Fleet children keep the default account until a
   fleet asks for one.

## Consequences

- A platform binds a role to exactly one model: create the account, bind
  the role (Pod Identity association or annotation), set the field.
- The operator needs no new RBAC: the Deployment controller, not the
  operator, creates the pods.
- Not decided here: `automountServiceAccountToken: false` on model pods.
  vLLM never calls the Kubernetes API, so the token is not needed, but the
  cloud identity webhooks project their own tokens and the change rolls
  every pod; it is a separate decision with its own test.
