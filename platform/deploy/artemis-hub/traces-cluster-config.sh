#!/bin/sh
# Builds the Secret artemis-traces-cluster (ingester.toml, distributor.toml,
# querier.toml, history-tokens) from the single store's live config
# (Secret artemis-traces-config), so the credential hashes stay out of git.
#
#   HISTORY_UNTIL_MS=<epoch ms> [REPLICATION=2] sh traces-cluster-config.sh
#
# HISTORY_UNTIL_MS: when writes moved to the distributors; queriers also ask
# the single store (history) for windows that start before it.
set -eu
: "${HISTORY_UNTIL_MS:?set HISTORY_UNTIL_MS (epoch ms of the write cut-over)}"
# REPLICATION: owners per trace. Every role gets the same ring; ingesters
# find themselves in it by $HOSTNAME. Raising it: restart the ingesters,
# then the queriers, then the distributors (replication-plan.md). Going
# back to 1 after writes at 2 makes queriers count the copies twice.
REPLICATION=${REPLICATION:-2}
ENV="$HOME/.config/artemis-hub/tokens.env"
TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
kubectl -n artemis get secret artemis-traces-config -o jsonpath='{.data.traces\.toml}' | base64 -d > "$TMP/base.toml"
CLUSTER=$(grep '^ARTEMIS_CLUSTER_TOKEN=' "$ENV" | cut -d= -f2)
READ=$(grep '^ARTEMIS_READ_TOKEN=' "$ENV" | cut -d= -f2)
CLUSTER_SHA=$(printf '%s' "$CLUSTER" | shasum -a 256 | cut -d' ' -f1)
printf 'artemis %s\n' "$READ" > "$TMP/history-tokens"
python3 -I - "$TMP" "$CLUSTER_SHA" "$HISTORY_UNTIL_MS" "$REPLICATION" <<'EOF'
import re, sys
out, cluster_sha, until = sys.argv[1], sys.argv[2], int(sys.argv[3])
replication = int(sys.argv[4])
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
    f'"http://artemis-traces-ingester-{i}.artemis-traces-ingester.artemis.svc.cluster.local:9011"'
    for i in range(3))
def no_comments(block):
    return re.sub(r"(?m)^#.*\n", "", block)

ingester_apm = pick("apm").replace(
    "[apm]\n",
    '[apm]\ninstance_label = "artemis_generator"\ninstance_env = "POD_NAME"\n', 1)
# 15 days (2026-12-22). A value saved on running ingesters through
# PUT /settings wins over this one.
# Versions after 0.2.212 can also thin: 30 days in all, past 15 only failed,
# slow and example traces and 1%. An ingester on a new volume starts with every
# trace for 15 days until it is sent the same:
# {"retention_secs":2592000,"disk_guard":null,
#  "thin":{"after_secs":1296000,"slow_ms":1000,"sample_ppm":10000}}
# With `thin` saved, versions up to 0.2.212 do not start (unknown field):
# PUT the settings without it first.
top_ingester = re.sub(r"(?m)^retention_secs = .*$", "retention_secs = 1296000", top)
assert "retention_secs = 1296000" in top_ingester
ingester = (top_ingester + no_comments(pick("limits", "indexes", "redact")) + no_comments(ingester_apm)
    + f'[[credentials]]\ntenant = "artemis"\ntoken_sha256 = "{cluster_sha}"\naccess = "read_write"\n'
    + f'[cluster]\nrole = "ingester"\ningesters = [{RING}]\nreplication = {replication}\n')

light = re.sub(r"(?m)^service_graph_enabled = .*$", "service_graph_enabled = false", top)
distributor = (light + no_comments(pick("limits"))
    + f"""[cluster]
role = "distributor"
ingesters = [{RING}]
replication = {replication}
spool_dir = "/var/lib/artemis/spool"
spool_max_bytes = 4294967296
# An ingester refuses (413, dropped here) a batch whose spans outgrow its
# accounting; Alloy's 4000-span batches were fine at about this size.
send_bytes = 1048576
tokens_file = "/etc/artemis/cluster/tokens"
""" + write)
querier = (light + no_comments(pick("limits"))
    + f"""[cluster]
role = "querier"
ingesters = [{RING}]
replication = {replication}
tokens_file = "/etc/artemis/cluster/tokens"
history = "http://artemis-traces.artemis.svc.cluster.local:9011"
history_until_ms = {until}
history_tokens_file = "/etc/artemis/cluster/history-tokens"
""" + read)
for role, body in [("ingester", ingester), ("distributor", distributor), ("querier", querier)]:
    open(f"{out}/{role}.toml", "w").write(body)
EOF
kubectl -n artemis create secret generic artemis-traces-cluster \
  --from-file=ingester.toml="$TMP/ingester.toml" \
  --from-file=distributor.toml="$TMP/distributor.toml" \
  --from-file=querier.toml="$TMP/querier.toml" \
  --from-file=history-tokens="$TMP/history-tokens" \
  --dry-run=client -o yaml | kubectl apply -f -
