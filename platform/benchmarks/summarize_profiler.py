#!/usr/bin/env python3
"""Retain every repetition and compare each profile with its repetition's control."""
import argparse
import json
from pathlib import Path
import statistics


def spread(values):
    return {"n":len(values),"min":min(values),"median":statistics.median(values),"max":max(values)}


def summarize(root):
    manifest = json.loads((root/"manifest.json").read_text())
    groups = []
    for threads in map(int,manifest["threads"].split(",")):
        for frequency in map(int,manifest["frequencies"].split(",")):
            repetitions = []
            for repetition in range(manifest["runs"]):
                case = root/f"threads-{threads}-hz-{frequency}-run-{repetition}"
                assert not list(case.glob("failure-*.log")), case
                work = json.loads((case/"work.json").read_text())
                control = json.loads((root/f"threads-{threads}-hz-0-run-{repetition}"/"work.json").read_text())
                assert work["iterations_per_thread"] == control["iterations_per_thread"] == manifest["iterations_per_thread"]
                assert work["states"] == control["states"] and work["threads"] == threads
                row = {"repetition":repetition,"target_wall_seconds":work["wall_ns"]/1e9,"target_cpu_seconds":work["cpu_ns"]/1e9,"target_process_peak_rss_bytes":work["process_peak_rss_bytes"],"target_operations_per_wall_second":threads*work["iterations_per_thread"]*1e9/work["wall_ns"],"paired_wall_change_percent":100*(work["wall_ns"]/control["wall_ns"]-1),"paired_cpu_change_percent":100*(work["cpu_ns"]/control["cpu_ns"]-1)}
                if frequency:
                    capture = json.loads((case/"capture.json").read_text())
                    ready = json.loads((case/"collector-ready.json").read_text())
                    row.update({"collector_process_cpu_seconds_before_output":capture["process_cpu_ns_before_output"]/1e9,"collector_process_peak_rss_bytes_before_output":capture["process_peak_rss_bytes_before_output"],"collector_setup_seconds":ready["setup_wall_ns"]/1e9,"collector_host_start_to_observed_ready_seconds":ready["host_docker_start_to_observed_ready_ns"]/1e9,"capture_seconds":capture["elapsed_ns"]/1e9,"samples":capture["sampled_events"],"aggregate_rows":len(capture["rows"]),"user_stack_failures":capture["counters"]["user_stack_failures"],"aggregation_drops":capture["counters"]["aggregation_drops"],"kernel_interrupt_invocations":capture["counters"]["interrupts"]})
                repetitions.append(row)
            groups.append({"threads":threads,"requested_frequency_hz":frequency,"runs":repetitions,"across_repetitions":{key:spread([row[key] for row in repetitions]) for key in repetitions[0] if key!="repetition"}})
    return {"schema_version":1,"scope":"finite known-frame-pointer CPU recurrence, isolated target/collector cgroups, warm caches; paired by repetition with rotated mode order; changes may include host/VM noise","kernel_cpu_scope":"collector process CPU excludes most probe execution in interrupted tasks/IRQ context; paired target perturbation is an observation, not isolated kernel CPU attribution","groups":groups}


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory",type=Path)
    print(json.dumps(summarize(parser.parse_args().directory),indent=2))
