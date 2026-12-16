#!/bin/sh
# Builds the Secret artemis-logs-cluster (ingester.toml, distributor.toml,
# querier.toml, history-tokens) from the single store's live config
# (Secret artemis-logs-config), so the credential hashes stay out of git.
#
#   HISTORY_UNTIL_MS=<epoch ms> [REPLICATION=2] sh logs-cluster-config.sh
#
# HISTORY_UNTIL_MS: when writes moved to the distributors; queriers also ask
# the single store (history) for windows that start before it.
# REPLICATION (default 2, the hub since 2026-12-05; going back to 1 would
# make queriers count the RF=2 copies twice): owners per stream. Every role gets the same ring:
# ingesters need it to answer only the streams they first-own among the
# live ones (x-artemis-live). Raising it: restart the ingesters first, then
# the queriers, then the distributors (docs/development/replication-plan.md).
set -eu
REPLICATION=${REPLICATION:-2}
: "${HISTORY_UNTIL_MS:?set HISTORY_UNTIL_MS (epoch ms of the write cut-over)}"
ENV="$HOME/.config/artemis-hub/tokens.env"
TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
kubectl -n artemis get secret artemis-logs-config -o jsonpath='{.data.logs\.toml}' | base64 -d > "$TMP/base.toml"
CLUSTER=$(grep '^ARTEMIS_CLUSTER_TOKEN=' "$ENV" | cut -d= -f2)
READ=$(grep '^ARTEMIS_READ_TOKEN=' "$ENV" | cut -d= -f2)
CLUSTER_SHA=$(printf '%s' "$CLUSTER" | shasum -a 256 | cut -d' ' -f1)
printf 'artemis %s\n' "$READ" > "$TMP/history-tokens"
python3 -I - "$TMP" "$CLUSTER_SHA" "$HISTORY_UNTIL_MS" "$REPLICATION" <<'EOF'
import re, sys
out, cluster_sha, until, replication = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
text = open(f"{out}/base.toml").read()
# Split into the top-level keys and [table] / [[array]] blocks.
parts = re.split(r"(?m)^(?=\[)", text)
top, blocks = parts[0], parts[1:]
def name(block):
    return re.match(r"\[\[?([^\]]+)\]", block).group(1)
def pick(*names):
    return "".join(b for b in blocks if name(b).split(".")[0] in names)
creds = [b for b in blocks if name(b) == "credentials"]
write = "".join(b for b in creds if 'access = "write"' in b)
read = "".join(b for b in creds if 'access = "read"' in b)
assert write and read, "credentials not found"
RING = ", ".join(
    f'"http://artemis-logs-ingester-{i}.artemis-logs-ingester.artemis.svc.cluster.local:9013"'
    for i in range(3))
def no_comments(block):
    return re.sub(r"(?m)^#.*\n", "", block)

shared = no_comments(pick("limits", "loki_compat", "otlp"))
ingester = (top + shared
    + f'[[credentials]]\ntenant = "artemis"\ntoken_sha256 = "{cluster_sha}"\naccess = "read_write"\n'
    + f'[cluster]\nrole = "ingester"\ningesters = [{RING}]\nreplication = {replication}\n')
distributor = (top + shared
    + f"""[cluster]
role = "distributor"
ingesters = [{RING}]
replication = {replication}
spool_dir = "/var/lib/artemis/spool"
spool_max_bytes = 4294967296
send_bytes = 4194304
tokens_file = "/etc/artemis/cluster/tokens"
""" + write)
querier = (top + shared
    + f"""[cluster]
role = "querier"
ingesters = [{RING}]
replication = {replication}
tokens_file = "/etc/artemis/cluster/tokens"
history = "http://artemis-logs.artemis.svc.cluster.local:9013"
history_until_ms = {until}
history_tokens_file = "/etc/artemis/cluster/history-tokens"
""" + read)
for role, body in [("ingester", ingester), ("distributor", distributor), ("querier", querier)]:
    open(f"{out}/{role}.toml", "w").write(body)
EOF
kubectl -n artemis create secret generic artemis-logs-cluster \
  --from-file=ingester.toml="$TMP/ingester.toml" \
  --from-file=distributor.toml="$TMP/distributor.toml" \
  --from-file=querier.toml="$TMP/querier.toml" \
  --from-file=history-tokens="$TMP/history-tokens" \
  --dry-run=client -o yaml | kubectl apply -f -
