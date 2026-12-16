#!/bin/sh
# Builds the Secret artemis-profiles-cluster (ingester.toml, distributor.toml,
# querier.toml, history-tokens) from the single store's live config
# (Secret artemis-profiles-config), so the credential hashes stay out of git.
#
#   HISTORY_UNTIL_MS=<epoch ms> [REPLICATION=2 REPLICATED_SINCE_MS=<epoch ms>] sh profiles-cluster-config.sh
#
# HISTORY_UNTIL_MS: when writes moved to the distributors; queriers also ask
# the single store (history) for windows that start before it.
# REPLICATION / REPLICATED_SINCE_MS: owners per series and the profile time
# from which they apply (a few minutes ahead when raising it; then keep it
# fixed). Every role gets the same ring. Raising it: restart the ingesters,
# then the queriers, then the distributors (replication-plan.md).
set -eu
REPLICATION=${REPLICATION:-2}
REPLICATED_SINCE_MS=${REPLICATED_SINCE_MS:-1796449672000}
if [ "$REPLICATION" -gt 1 ] && [ "$REPLICATED_SINCE_MS" -eq 0 ]; then
  echo "REPLICATION above 1 needs REPLICATED_SINCE_MS" >&2; exit 1
fi
: "${HISTORY_UNTIL_MS:?set HISTORY_UNTIL_MS (epoch ms of the write cut-over)}"
ENV="$HOME/.config/artemis-hub/tokens.env"
TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
kubectl -n artemis get secret artemis-profiles-config -o jsonpath='{.data.profiles\.toml}' | base64 -d > "$TMP/base.toml"
CLUSTER=$(grep '^ARTEMIS_CLUSTER_TOKEN=' "$ENV" | cut -d= -f2)
READ=$(grep '^ARTEMIS_READ_TOKEN=' "$ENV" | cut -d= -f2)
CLUSTER_SHA=$(printf '%s' "$CLUSTER" | shasum -a 256 | cut -d' ' -f1)
printf 'artemis %s\n' "$READ" > "$TMP/history-tokens"
python3 -I - "$TMP" "$CLUSTER_SHA" "$HISTORY_UNTIL_MS" "$REPLICATION" "$REPLICATED_SINCE_MS" <<'EOF'
import re, sys
out, cluster_sha, until = sys.argv[1], sys.argv[2], int(sys.argv[3])
replication, since = int(sys.argv[4]), int(sys.argv[5])
REPL = f"replication = {replication}\nreplicated_since_ms = {since}\n"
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
    f'"http://artemis-profiles-ingester-{i}.artemis-profiles-ingester.artemis.svc.cluster.local:9015"'
    for i in range(3))
def no_comments(block):
    return re.sub(r"(?m)^#.*\n", "", block)

shared = ""
ingester = (top + shared
    + f'[[credentials]]\ntenant = "artemis"\ntoken_sha256 = "{cluster_sha}"\naccess = "read_write"\n'
    + f'[cluster]\nrole = "ingester"\ningesters = [{RING}]\n' + REPL)
distributor = (top + shared
    + f"""[cluster]
role = "distributor"
ingesters = [{RING}]
{REPL}spool_dir = "/var/lib/artemis/spool"
spool_max_bytes = 4294967296
send_bytes = 8388608
tokens_file = "/etc/artemis/cluster/tokens"
""" + write)
querier = (top + shared
    + f"""[cluster]
role = "querier"
ingesters = [{RING}]
{REPL}tokens_file = "/etc/artemis/cluster/tokens"
history = "http://artemis-profiles.artemis.svc.cluster.local:9015"
history_until_ms = {until}
history_tokens_file = "/etc/artemis/cluster/history-tokens"
""" + read)
for role, body in [("ingester", ingester), ("distributor", distributor), ("querier", querier)]:
    open(f"{out}/{role}.toml", "w").write(body)
EOF
kubectl -n artemis create secret generic artemis-profiles-cluster \
  --from-file=ingester.toml="$TMP/ingester.toml" \
  --from-file=distributor.toml="$TMP/distributor.toml" \
  --from-file=querier.toml="$TMP/querier.toml" \
  --from-file=history-tokens="$TMP/history-tokens" \
  --dry-run=client -o yaml | kubectl apply -f -
