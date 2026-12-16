#!/usr/bin/env python3
"""Adapt the shared native collector harness environment to installed RN release apps."""
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
import runtime_check


def run():
    platform = os.environ['ARTEMIS_RN_DEVICE_PLATFORM']
    config = {
        'endpoint': os.environ['ARTEMIS_RUM_ENDPOINT'],
        'public_key': Path(os.environ['ARTEMIS_RUM_PUBLIC_KEY_FILE']).read_text().strip(),
        'ca': Path(os.environ['ARTEMIS_RUM_TEST_CA_FILE']).read_text(),
        'backend': os.environ.get('ARTEMIS_RUM_BACKEND_URL', os.environ['ARTEMIS_RUM_ENDPOINT'] + '/health'),
    }
    runtime_check.OUTPUT.mkdir(parents=True, exist_ok=True)
    log = runtime_check.OUTPUT / ('react-native-' + platform + '-collector-runtime.log')
    process = None
    booted_here = False
    reversed_ports = []
    app = 'com.artemisrumrnfixture'
    if platform == 'android':
        sdk = Path(os.environ.get('ANDROID_HOME', Path.home() / 'Library/Android/sdk'))
        adb = [str(sdk / 'platform-tools/adb'), '-s', os.environ.get('ARTEMIS_RN_ANDROID_DEVICE', 'emulator-5580')]
        command = runtime_check.command
        command(adb + ['install', '-r', str(runtime_check.FIXTURE / 'android/app/build/outputs/apk/release/app-release.apk')])
        command(adb + ['shell', 'am', 'force-stop', app])
        location = '/sdcard/Android/data/' + app + '/files/collector.json'
    try:
        with tempfile.TemporaryDirectory(prefix='artemis-rn-app-') as temporary:
            configuration = Path(temporary) / 'collector.json'
            configuration.write_text(json.dumps(config))
            configuration.chmod(0o600)
            if platform == 'android':
                from urllib.parse import urlparse
                ports = {urlparse(config[key]).port for key in ('endpoint', 'backend')}
                current = command(adb + ['reverse', '--list'])
                for port in ports:
                    target = 'tcp:' + str(port)
                    if not any(line.split()[-2:] == [target, target] for line in current.splitlines()):
                        command(adb + ['reverse', target, target]); reversed_ports.append(target)
                command(adb + ['shell', 'mkdir', '-p', str(Path(location).parent)])
                command(adb + ['push', str(configuration), location])
                command(adb + ['shell', 'am', 'start', '-W', '-n', app + '/.MainActivity'])
                pid = command(adb + ['shell', 'pidof', app])
                assert pid.isdecimal()
            else:
                device = os.environ['ARTEMIS_RN_IOS_DEVICE']
                rows = json.loads(runtime_check.command(['xcrun', 'simctl', 'list', 'devices', 'available', '--json']))
                match = next(d for values in rows['devices'].values() for d in values if d['udid'] == device)
                booted_here = match['state'] != 'Booted'
                if booted_here: runtime_check.command(['xcrun', 'simctl', 'boot', device])
                runtime_check.command(['xcrun', 'simctl', 'bootstatus', device, '-b'], timeout=120)
                runtime_check.command(['xcrun', 'simctl', 'install', device, str(runtime_check.FIXTURE / 'ios/DerivedData/Build/Products/Release-iphonesimulator/ArtemisRumRNFixture.app')])
                environment = os.environ.copy()
                environment['SIMCTL_CHILD_ARTEMIS_RN_COLLECTOR_CONFIG'] = str(configuration)
                output = log.open('w')
                process = subprocess.Popen(['xcrun', 'simctl', 'launch', '--terminate-running-process', '--console', device, 'org.reactjs.native.example.ArtemisRumRNFixture'], stdout=output, stderr=output, env=environment)
            for _ in range(180):
                if platform == 'android':
                    text = command(adb + ['logcat', '-d', '--pid=' + pid, '-v', 'brief'])
                    log.write_text(text)
                else:
                    text = log.read_text()
                if 'ARTEMIS_RN_FIXTURE_FAIL' in text: raise RuntimeError('RN release collector fixture failed')
                for line in text.splitlines():
                    if runtime_check.MARKER in line:
                        result = json.loads(line.split(runtime_check.MARKER, 1)[1])
                        assert result['sentBeforeReset'] == 9, 'native HTTPS upload failed or sent unexpected events'
                        assert 'ARTEMIS_RN_COLLECTOR_RETRY_VERIFIED' in text, 'native ambiguous retry changed payload'
                        identity = re.search(r'ARTEMIS_RN_COLLECTOR_SESSION ([a-f0-9]{32})', text)
                        assert identity and result['consentRevoked'] and result['hermesRejections'] and result['reactNavigation']
                        print(json.dumps({'session_id': identity.group(1), 'consent_revoked': True, 'sent_events': 9}))
                        return
                time.sleep(0.25)
            raise RuntimeError('RN collector runtime audit timeout')
    finally:
        if platform == 'android':
            command(adb + ['shell', 'am', 'force-stop', app])
            command(adb + ['shell', 'rm', '-f', location])
            for target in reversed_ports: command(adb + ['reverse', '--remove', target])
        else:
            if process is not None:
                process.terminate()
                try: process.wait(timeout=5)
                except subprocess.TimeoutExpired: process.kill(); process.wait(timeout=5)
                output.close()
            subprocess.run(['xcrun', 'simctl', 'terminate', device, 'org.reactjs.native.example.ArtemisRumRNFixture'], capture_output=True, timeout=10)
            if booted_here: runtime_check.command(['xcrun', 'simctl', 'shutdown', device])


if __name__ == '__main__':
    run()
