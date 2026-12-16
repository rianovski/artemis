#!/usr/bin/env python3
"""Verify journald backfill, live export, cursor resume and filtering on Flatcar."""

import argparse
import json
import shlex
import subprocess
import time


UNIT = "artemis-journal-fixture.service"
SERVICE = "artemis@agent.service"
SOURCE = "flatcar-journal"


def run(ssh):
    def guest(*args, check=True):
        return subprocess.run([*ssh, shlex.join(args)], capture_output=True, text=True,
                              check=check, timeout=20)

    def root(command):
        return guest("sudo", "bash", "-c", command).stdout

    guest("sudo", "test", "-f", "/run/artemis-disposable-validation")
    query = r'''
set -euo pipefail
source /etc/artemis/gateway.env
printf 'header = "Authorization: Bearer %s"\n' "$ARTEMIS_BACKEND_TOKEN" |
  curl --config - -fsSG http://127.0.0.1:9013/loki/api/v1/query_range \
    -H 'X-Loki-Response-Encoding-Flags: categorize-labels' \
    --data-urlencode 'query={service_name="flatcar-journal"}' \
    --data-urlencode 'direction=forward' \
    --data-urlencode "start=$(date -d '1 hour ago' +%s)000000000" \
    --data-urlencode "end=$(date +%s)999999999"
'''

    def verify(expected):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            result = json.loads(root(query))["data"]["result"]
            rows = [row for stream in result for row in stream["values"]]
            messages = [row[1] for row in rows]
            if messages == expected:
                return rows
            assert messages == expected[:len(messages)], messages
            time.sleep(0.15)
        raise AssertionError(f"expected {expected}, observed {messages}")

    def emit(message):
        guest("sudo", "systemd-run", f"--unit={UNIT}", "--wait", "--collect", "/usr/bin/echo", message)

    def child_pid():
        parent = guest("systemctl", "show", "-p", "MainPID", "--value", SERVICE).stdout.strip()
        assert parent.isdecimal() and int(parent) > 1
        child = guest("sudo", "pgrep", "-P", parent, "-x", "journalctl").stdout.strip()
        assert child.isdecimal() and int(child) > 1
        return child

    before = "artemis-journal-before"
    live = "artemis-journal-live"
    resumed = "artemis-journal-resumed"
    verify([before])
    emit(live)
    verify([before, live])
    previous = child_pid()
    guest("sudo", "kill", "-TERM", previous)
    emit(resumed)
    rows = verify([before, live, resumed])
    current = child_pid()
    assert current != previous
    emit("artemis-journal-filtered")
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        output = guest("curl", "-fsS", "http://127.0.0.1:8080/logs/metrics").stdout
        metrics = dict(line.split() for line in output.splitlines())
        if int(metrics["artemis_log_filtered_records_total"]) > 0:
            break
        time.sleep(0.1)
    else:
        raise AssertionError("journal filter did not take effect")
    verify([before, live, resumed])
    journal = guest("sudo", "journalctl", "--quiet", "--no-pager", "--output=json",
                    "--output-fields=MESSAGE,PRIORITY", f"_SYSTEMD_UNIT={UNIT}").stdout
    by_message = {record["MESSAGE"]: record for record in map(json.loads, journal.splitlines())}
    for stamp, message, row in rows:
        metadata = row["structuredMetadata"]
        assert int(stamp) == int(by_message[message]["__REALTIME_TIMESTAMP"]) * 1000
        assert metadata["log_systemd_unit"] == UNIT
        assert metadata["log_priority"] == by_message[message]["PRIORITY"]
    guest("sudo", "systemctl", "stop", SERVICE)
    assert guest("sudo", "kill", "-0", current, check=False).returncode != 0
    print(json.dumps({"systemd_unit": UNIT, "service_name": SOURCE, "journal_records": len(rows),
                      "backfill": True, "live": True, "resume_after_child_exit": True,
                      "exact_timestamps": True, "priority_and_unit": True, "filter": True,
                      "child_stopped_with_agent": True}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ssh-config", required=True)
    parser.add_argument("host")
    args = parser.parse_args()
    run(["ssh", "-F", args.ssh_config, "-o", "BatchMode=yes", args.host])
