#!/bin/sh
# Record every query the Artemis Insight Artemis package can send to the hub.
#
# The test in console-corpus/ is laid over the package with `go test -overlay`
# (nothing is written into the Artemis Insight tree). It calls every exported Service
# method against a recorder, once with empty answers and once with one fake
# series/trace per answer, so code paths that need a result run too.
#
# Usage: scripts/collect-console-corpus.sh <console checkout> <out-dir>
# Then:  python3 -I scripts/hub_corpus.py <raw-dir> tests/hub-corpus --code <out-dir>/*.json
set -eu
repo=$(cd "${1:?console checkout}" && pwd)
out=$(mkdir -p "${2:?output directory}" && cd "$2" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
pkg=$repo/services/api/internal/observability/artemis
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$here/console-corpus/zz_corpus_dump_test.go.txt" "$work/zz_corpus_dump_test.go"
printf '{"Replace":{"%s/zz_corpus_dump_test.go":"%s/zz_corpus_dump_test.go"}}' "$pkg" "$work" > "$work/overlay.json"
cd "$repo/services/api"
for fill in 0 1; do
  CORPUS_DUMP_FILL=$fill CORPUS_DUMP_OUT="$out/console-code-$fill.json" \
    go test -overlay "$work/overlay.json" -run TestZZCorpusDump -count=1 ./internal/observability/artemis/
done
git -C "$repo" rev-parse HEAD > "$out/console-commit.txt"
