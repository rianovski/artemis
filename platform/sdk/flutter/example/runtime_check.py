#!/usr/bin/env python3
"""Run the actual installed Flutter fixture; optional private collector configuration."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
from urllib.parse import urlparse

FIXTURE = Path(__file__).resolve().parent
OUTPUT = FIXTURE.parent / 'artifacts'
MARKER = 'ARTEMIS_FLUTTER_FIXTURE '

def command(args, timeout=60):
    result = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
    if result.returncode:
        raise RuntimeError('Fixture command failed: ' + ' '.join(args[:3]))
    return result.stdout.strip()

def run(platform, android_device='emulator-5580', ios_device=None):
    OUTPUT.mkdir(exist_ok=True)
    collector = 'ARTEMIS_RUM_ENDPOINT' in os.environ
    config = None
    if collector:
        config = {'endpoint': os.environ['ARTEMIS_RUM_ENDPOINT'],
                  'public_key': Path(os.environ['ARTEMIS_RUM_PUBLIC_KEY_FILE']).read_text().strip(),
                  'ca': Path(os.environ['ARTEMIS_RUM_TEST_CA_FILE']).read_text(),
                  'backend': os.environ.get('ARTEMIS_RUM_BACKEND_URL', os.environ['ARTEMIS_RUM_ENDPOINT'] + '/health')}
    transport = os.environ.get('ARTEMIS_FLUTTER_TRACE_TRANSPORT', 'native')
    if config and transport != 'native': config['dart_network'] = transport
    log = OUTPUT / (platform + ('-' + transport + '-collector' if collector else '-offline') + '-runtime.log')
    booted_here = False
    reversed_ports = []
    process = None
    output = None
    if platform == 'android':
        adb = [str(Path(os.environ.get('ANDROID_HOME', Path.home() / 'Library/Android/sdk')) / 'platform-tools/adb'), '-s', android_device]
        app = 'io.artemis.artemis_rum_example'
        location = '/sdcard/Android/data/' + app + '/files/collector.json'
    else:
        if not ios_device: raise ValueError('iOS device required')
        app = 'io.artemis.artemisRumExample'
    try:
        with tempfile.TemporaryDirectory(prefix='artemis-flutter-fixture-') as temporary:
            configuration = Path(temporary) / 'collector.json'
            if config:
                configuration.write_text(json.dumps(config)); configuration.chmod(0o600)
            if platform == 'android':
                command(adb + ['install', '-r', str(FIXTURE / 'build/app/outputs/flutter-apk/app-release.apk')])
                command(adb + ['shell', 'am', 'force-stop', app])
                command(adb + ['shell', 'mkdir', '-p', str(Path(location).parent)])
                command(adb + ['shell', 'rm', '-f', location])
                if config:
                    current = command(adb + ['reverse', '--list'])
                    ports = {urlparse(config[key]).port for key in ('endpoint', 'backend')}
                    redirect_port = os.environ.get('ARTEMIS_RUM_REDIRECT_PORT')
                    if redirect_port:
                        port = int(redirect_port)
                        if not 1 <= port <= 65535: raise ValueError('Invalid redirect fixture port')
                        ports.add(port)
                    for port in ports:
                        target = 'tcp:' + str(port)
                        if not any(line.split()[-2:] == [target, target] for line in current.splitlines()):
                            command(adb + ['reverse', target, target]); reversed_ports.append(target)
                    command(adb + ['push', str(configuration), location])
                command(adb + ['shell', 'am', 'start', '-W', '-n', app + '/.MainActivity'])
                pid = command(adb + ['shell', 'pidof', app]); assert pid.isdecimal()
            else:
                rows = json.loads(command(['xcrun', 'simctl', 'list', 'devices', 'available', '--json']))
                device = next(d for group in rows['devices'].values() for d in group if d['udid'] == ios_device)
                booted_here = device['state'] != 'Booted'
                if booted_here: command(['xcrun', 'simctl', 'boot', ios_device])
                command(['xcrun', 'simctl', 'bootstatus', ios_device, '-b'], 120)
                command(['xcrun', 'simctl', 'install', ios_device, str(FIXTURE / 'build/ios/iphonesimulator/Runner.app')])
                environment = os.environ.copy()
                if config: environment['SIMCTL_CHILD_ARTEMIS_FLUTTER_COLLECTOR_CONFIG'] = str(configuration)
                output = log.open('w')
                process = subprocess.Popen(['xcrun', 'simctl', 'launch', '--terminate-running-process', '--console', ios_device, app], stdout=output, stderr=output, env=environment)
            for _ in range(240):
                if platform == 'android':
                    text = command(adb + ['logcat', '-d', '--pid=' + pid, '-v', 'brief']); log.write_text(text)
                else: text = log.read_text()
                for line in text.splitlines():
                    if MARKER in line:
                        checks = json.loads(line.split(MARKER, 1)[1])
                        assert all(value for key, value in checks.items() if key != 'delivered'), checks
                        if collector:
                            assert checks['delivered'], 'Collector did not deliver five events'
                            assert 'ARTEMIS_FLUTTER_COLLECTOR_RETRY_VERIFIED' in text, 'Committed response loss did not retry identical payload'
                            identity = re.search(r'ARTEMIS_FLUTTER_COLLECTOR_SESSION ([a-f0-9]{32})', text)
                            assert identity
                            return {'session_id': identity.group(1), 'consent_revoked': checks['revoked'], 'sent_events': 5}
                        return {'platform': platform, 'transport': 'offline', 'checks': checks}
                time.sleep(0.25)
            raise RuntimeError('Flutter fixture runtime audit timeout')
    finally:
        if platform == 'android':
            command(adb + ['shell', 'am', 'force-stop', app])
            command(adb + ['shell', 'rm', '-f', location])
            for target in reversed_ports: command(adb + ['reverse', '--remove', target])
        else:
            if process:
                process.terminate()
                try: process.wait(timeout=5)
                except subprocess.TimeoutExpired: process.kill(); process.wait(timeout=5)
            if output: output.close()
            subprocess.run(['xcrun', 'simctl', 'terminate', ios_device, app], capture_output=True, timeout=30)
            if booted_here: command(['xcrun', 'simctl', 'shutdown', ios_device])

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', choices=['android', 'ios'], default=os.environ.get('ARTEMIS_FLUTTER_DEVICE_PLATFORM'))
    parser.add_argument('--android-device', default=os.environ.get('ARTEMIS_FLUTTER_ANDROID_DEVICE', 'emulator-5580'))
    parser.add_argument('--ios-device', default=os.environ.get('ARTEMIS_FLUTTER_IOS_DEVICE'))
    args = parser.parse_args()
    print(json.dumps(run(args.platform, args.android_device, args.ios_device)))
