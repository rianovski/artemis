#!/usr/bin/env python3
"""Run the iOS native display sampler fixture without starting the JS fixture."""
import argparse
import json
import os
import subprocess
import time
from runtime_check import command, FIXTURE, OUTPUT


def run(device):
    rows = json.loads(command(['xcrun', 'simctl', 'list', 'devices', 'available', '--json']))
    match = next(d for values in rows['devices'].values() for d in values if d['udid'] == device)
    booted_here = match['state'] != 'Booted'
    process = None
    bundle = 'org.reactjs.native.example.ArtemisRumRNFixture'
    OUTPUT.mkdir(parents=True, exist_ok=True)
    log = OUTPUT / 'react-native-ios-native-frames.log'
    try:
        if booted_here: command(['xcrun', 'simctl', 'boot', device])
        command(['xcrun', 'simctl', 'bootstatus', device, '-b'], timeout=120)
        command(['xcrun', 'simctl', 'install', device, str(FIXTURE / 'ios/DerivedData/Build/Products/Release-iphonesimulator/ArtemisRumRNFixture.app')])
        environment = os.environ.copy()
        environment['SIMCTL_CHILD_ARTEMIS_RN_NATIVE_FRAMES'] = '1'
        with log.open('w') as output:
            process = subprocess.Popen(['xcrun', 'simctl', 'launch', '--terminate-running-process', '--console', device, bundle], stdout=output, stderr=output, env=environment)
            for _ in range(120):
                text = log.read_text()
                if 'ARTEMIS_RN_NATIVE_FRAMES fail' in text: raise RuntimeError('Native frame sampler fixture failed')
                if 'ARTEMIS_RN_NATIVE_FRAMES pass' in text:
                    report = {'status': 'pass', 'platform': 'ios', 'source': 'CADisplayLink',
                              'checks': ['real native callbacks', 'default denial', 'unapproved label rejection', 'single bounded sample', 'scene deactivation stops sampling', 'old-account sample fenced'], 'pilot': False}
                    (OUTPUT / 'react-native-ios-native-frames.json').write_text(json.dumps(report, indent=2) + '\n')
                    print(json.dumps(report))
                    return
                if process.poll() is not None: raise RuntimeError('Native frame fixture exited before result')
                time.sleep(0.25)
            raise RuntimeError('Native frame sampler fixture timeout')
    finally:
        if process is not None:
            process.terminate()
            try: process.wait(timeout=5)
            except subprocess.TimeoutExpired: process.kill(); process.wait(timeout=5)
        subprocess.run(['xcrun', 'simctl', 'terminate', device, bundle], capture_output=True, timeout=10)
        if booted_here: command(['xcrun', 'simctl', 'shutdown', device])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--ios-device', required=True)
    args = parser.parse_args()
    OUTPUT.mkdir(parents=True, exist_ok=True)
    report = OUTPUT / 'react-native-ios-native-frames.json'
    report.write_text(json.dumps({'status': 'running', 'platform': 'ios', 'pilot': False}) + '\n')
    try:
        run(args.ios_device)
    except BaseException:
        report.write_text(json.dumps({'status': 'fail', 'platform': 'ios', 'pilot': False}) + '\n')
        raise
