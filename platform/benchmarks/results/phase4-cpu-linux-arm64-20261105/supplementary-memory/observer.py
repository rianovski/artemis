#!/usr/bin/env python3
"""Observe charged collector memory from outside its cgroup in the local Colima VM."""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import secrets
import selectors
import subprocess
import time


def command(*args):
    result = subprocess.run(args, capture_output=True, text=True, timeout=15)
    if result.returncode:
        raise RuntimeError(result.stdout + result.stderr)
    return result.stdout


def guest_file(path):
    assert re.fullmatch(r"/[a-zA-Z0-9_./-]+", path) and ".." not in PurePosixPath(path).parts
    return command("colima","ssh","--","cat",path)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output",type=Path,required=True)
    args = parser.parse_args()
    assert command("docker","context","show").strip() == "colima", "this observer is specifically for the local Colima VM"
    assert not command("docker","ps","-q").strip(), "observe without unrelated containers"
    args.output.mkdir(parents=True,exist_ok=False)
    names = []
    try:
        target = "artemis-profiler-memory-target-"+secrets.token_hex(5);names.append(target)
        command("docker","run","-d","--name",target,"--network=none","--user=0:0","--read-only","--cap-drop=ALL","--security-opt=no-new-privileges:true","--cpus=0.5","--memory=128m","--pids-limit=16","--entrypoint","/usr/local/bin/artemis-cpu-fixture","artemis-profiler-test:phase4")
        for label, rows, stacks in [("default",4096,8192),("reduced",1,64)]:
            name="artemis-profiler-memory-"+secrets.token_hex(5);names.append(name)
            run=["docker","run","--name",name,"--network=none","--pid=container:"+target,"--user=0:0","--read-only","--cap-drop=ALL","--cap-add=BPF","--cap-add=PERFMON","--cap-add=SETUID","--cap-add=SETGID","--security-opt=no-new-privileges:true","--cpus=1","--memory=256m","--pids-limit=16","artemis-profiler:phase4","--pid","1","--duration","30","--notify-ready","--max-rows",str(rows),"--stack-entries",str(stacks)]
            process=subprocess.Popen(run,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
            try:
                with selectors.DefaultSelector() as selector:
                    selector.register(process.stderr,selectors.EVENT_READ)
                    assert selector.select(10)
                    ready=json.loads(process.stderr.readline())
                assert ready["event"]=="capture_ready" and ready["uid"]==65532 and ready["cap_eff"]==0
                inspect=json.loads(command("docker","inspect",name))[0]
                pid=inspect["State"]["Pid"]; cid=inspect["Id"]
                cgroup=guest_file(f"/proc/{pid}/cgroup").strip().split("0::",1)[1]
                assert cid in cgroup, "guest PID does not belong to the owned Docker container"
                base="/sys/fs/cgroup"+cgroup
                time.sleep(0.1)
                memory={key:guest_file(base+"/"+key) for key in ["memory.current","memory.peak","memory.stat","memory.max"]}
                status=guest_file(f"/proc/{pid}/status")
                fields={line.split(":",1)[0]:line.split(":",1)[1].strip() for line in status.splitlines() if ":" in line}
                assert fields["Uid"].split()==["65532"]*4 and int(fields["CapEff"],16)==0
                result={"kind":"supplementary_live_colima_cgroup_observation","label":label,"count_rows":rows,"stack_entries":stacks,"image_id":inspect["Image"],"collector_uid":65532,"collector_cap_eff":0,"memory_current_bytes":int(memory["memory.current"]),"memory_peak_bytes":int(memory["memory.peak"]),"memory_limit_bytes":int(memory["memory.max"]),"process_rss_bytes":int(fields["VmRSS"].split()[0])*1024,"process_hwm_bytes":int(fields["VmHWM"].split()[0])*1024,"memory_stat":{line.split()[0]:int(line.split()[1]) for line in memory["memory.stat"].splitlines()},"scope":"live collector with attached maps; observer outside its cgroup; one observation per configuration; charged cgroup includes kernel/file/anonymous accounting, not isolated map allocation"}
                (args.output/f"{label}.json").write_text(json.dumps(result,indent=2)+"\n")
                command("docker","kill","--signal","TERM",name)
                stdout,stderr=process.communicate(timeout=5)
                assert process.returncode==1 and not stdout and "capture cancelled" in stderr
                command("docker","rm",name)
                print(json.dumps({key:result[key] for key in ["label","memory_current_bytes","memory_peak_bytes","process_hwm_bytes"]}),flush=True)
            finally:
                if process.poll() is None:
                    subprocess.run(["docker","rm","-f",name],capture_output=True,timeout=15)
                    process.wait(timeout=5)
        (args.output/"observer-source-sha256.txt").write_text(hashlib.sha256(Path(__file__).read_bytes()).hexdigest()+"\n")
    finally:
        for name in names:
            subprocess.run(["docker","rm","-f",name],capture_output=True,timeout=15)


if __name__=="__main__":
    main()
