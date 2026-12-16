#!/usr/bin/env python3
"""Cancel an attached collector after privilege drop, without killing its target."""
import json
import selectors
import secrets
import subprocess
import time


def docker(*args):
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=15)
    if result.returncode:
        raise RuntimeError(result.stdout + result.stderr)
    return result.stdout


def main():
    target = "artemis-profiler-cancel-target-" + secrets.token_hex(5)
    collectors = []
    try:
        docker("run","-d","--name",target,"--network=none","--user=0:0","--read-only","--cap-drop=ALL","--security-opt=no-new-privileges:true","--cpus=0.5","--memory=128m","--pids-limit=16","--entrypoint","/usr/local/bin/artemis-cpu-fixture","artemis-profiler-test:phase4")
        for signal in ["TERM","INT"]:
            name = "artemis-profiler-cancel-" + secrets.token_hex(5); collectors.append(name)
            command = ["docker","run","--name",name,"--network=none","--pid=container:"+target,"--user=0:0","--read-only","--cap-drop=ALL","--cap-add=BPF","--cap-add=PERFMON","--cap-add=SETUID","--cap-add=SETGID","--security-opt=no-new-privileges:true","--cpus=1","--memory=256m","--pids-limit=16","artemis-profiler:phase4","--pid","1","--duration","30","--notify-ready"]
            process = subprocess.Popen(command,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
            try:
                with selectors.DefaultSelector() as selector:
                    selector.register(process.stderr,selectors.EVENT_READ)
                    assert selector.select(10), "collector readiness timed out"
                    ready = json.loads(process.stderr.readline())
                assert ready["event"] == "capture_ready" and ready["uid"] == 65532 and ready["cap_eff"] == 0
                started = time.perf_counter_ns()
                docker("kill","--signal",signal,name)
                stdout,stderr = process.communicate(timeout=5)
                assert process.returncode == 1 and not stdout and "capture cancelled" in stderr
                assert docker("inspect","--format","{{.State.Running}}",target).strip() == "true"
                print(json.dumps({"signal":signal,"attached_then_cancelled":True,"diagnostic_discarded":True,"exit_code":process.returncode,"target_still_alive":True,"controller_signal_to_exit_ns":time.perf_counter_ns()-started}),flush=True)
            finally:
                if process.poll() is None:
                    subprocess.run(["docker","rm","-f",name],capture_output=True,timeout=15)
                    process.wait(timeout=10)
        init_name = "artemis-profiler-cancel-init-"+secrets.token_hex(5);collectors.append(init_name)
        command = ["docker","run","--name",init_name,"--network=none","--user=0:0","--read-only","--cap-drop=ALL","--cap-add=BPF","--cap-add=PERFMON","--cap-add=SETUID","--cap-add=SETGID","--security-opt=no-new-privileges:true","--cpus=1","--memory=256m","--pids-limit=16","artemis-profiler:phase4","--pid","1","--duration","30","--notify-ready"]
        process = subprocess.Popen(command,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(process.stderr,selectors.EVENT_READ)
                assert selector.select(10)
                ready=json.loads(process.stderr.readline())
            assert ready["event"]=="capture_ready" and ready["uid"]==65532 and ready["cap_eff"]==0
            docker("kill","--signal","TERM",init_name)
            stdout,stderr=process.communicate(timeout=5)
            assert process.returncode==1 and not stdout and "capture cancelled" in stderr
            print(json.dumps({"signal":"TERM","collector_is_namespace_pid_1":True,"diagnostic_discarded":True,"exit_code":process.returncode}),flush=True)
        finally:
            if process.poll() is None:
                subprocess.run(["docker","rm","-f",init_name],capture_output=True,timeout=15)
                process.wait(timeout=10)
    finally:
        for name in collectors + [target]:
            subprocess.run(["docker","rm","-f",name],capture_output=True,timeout=15)


if __name__ == "__main__":
    main()
