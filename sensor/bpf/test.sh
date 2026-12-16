#!/bin/sh
set -eu
cd "$(dirname "$0")"
test_binary=$(mktemp "${TMPDIR:-/tmp}/artemis-flows-test.XXXXXX")
trap 'rm -f "$test_binary"' EXIT HUP INT TERM
${CC:-cc} -std=c11 -Wall -Wextra -Werror flows_test.c -o "$test_binary"
"$test_binary"
${CC:-cc} -std=c11 -Wall -Wextra -Werror -Wno-unused-function -DARTEMIS_HTTP_OFF flows_test.c -o "$test_binary"
"$test_binary"
