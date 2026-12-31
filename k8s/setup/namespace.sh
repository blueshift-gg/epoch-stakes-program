#!/usr/bin/env bash
# Creates the namespace epoch-stakes-<network>, copies default/ghcr-secret into
# it so its pod can pull the private image, and writes a kubeconfig that can
# deploy there and nowhere else. Run once per network by a cluster admin;
# running it again changes nothing.
#
#   k8s/setup/namespace.sh <network> <API server URL> <kubeconfig to write>
#
# The URL is the one GitHub's runners reach (the public one).
set -euo pipefail
umask 077

[ $# = 3 ] || { sed -n '2,9p' "$0" >&2; exit 2; }
network=$1 server=$2 out=$3
dir=$(cd "$(dirname "$0")" && pwd)
[ -f "$dir/../networks/$network.env" ] || { echo "no k8s/networks/$network.env" >&2; exit 2; }
[ ! -e "$out" ] || { echo "$out exists; not overwriting it" >&2; exit 1; }

export NAMESPACE="epoch-stakes-$network"
# shellcheck disable=SC2016
envsubst '${NAMESPACE}' <"$dir/namespace.yaml" | kubectl apply -f -

# The image is private: copy the cluster's GHCR pull secret, the one the other
# services use, without its owner metadata.
kubectl -n default get secret ghcr-secret -o json |
  python3 -c '
import json, os, sys
s = json.load(sys.stdin)
print(json.dumps({"apiVersion": "v1", "kind": "Secret", "type": s["type"], "data": s["data"],
                  "metadata": {"name": "ghcr-secret", "namespace": os.environ["NAMESPACE"]}}))' |
  kubectl apply -f -

token='' ca=''
for _ in $(seq 20); do
  token=$(kubectl -n "$NAMESPACE" get secret deployer-token -o jsonpath='{.data.token}' | base64 -d)
  ca=$(kubectl -n "$NAMESPACE" get secret deployer-token -o jsonpath='{.data.ca\.crt}')
  [ -n "$token" ] && [ -n "$ca" ] && break
  sleep 1
done
[ -n "$token" ] && [ -n "$ca" ] || { echo "the deployer token was not issued" >&2; exit 1; }

cat >"$out" <<EOF
apiVersion: v1
kind: Config
clusters:
  - name: cluster
    cluster:
      server: $server
      certificate-authority-data: $ca
users:
  - name: deployer
    user:
      token: $token
contexts:
  - name: deployer
    context:
      cluster: cluster
      user: deployer
      namespace: $NAMESPACE
current-context: deployer
EOF
echo "wrote $out"

# Without RBAC the API server lets any valid token do anything.
if [ "$(kubectl --kubeconfig "$out" auth can-i create deployments -n default 2>/dev/null)" = yes ]; then
  echo "WARNING: this kubeconfig can also change other namespaces: RBAC is off in this cluster" >&2
fi
