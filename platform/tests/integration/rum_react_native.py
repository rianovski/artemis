#!/usr/bin/env python3
"""Validate actual RN release runtimes against HTTPS collector and durable OTLP backend traces."""
import argparse
from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
from rum_native import ROOT, run

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', choices=['android', 'ios'], required=True)
    parser.add_argument('--android-device', default='emulator-5580')
    parser.add_argument('--ios-device')
    parser.add_argument('--redirect-probe', action='store_true', help='iOS: require generated context to be stripped on a redirect to an HTTP loopback sink')
    parser.add_argument('--rum', type=Path, default=ROOT / 'target/debug/artemis-rum')
    parser.add_argument('--traces', type=Path, default=ROOT / 'target/debug/artemis-traces')
    parser.add_argument('--report', type=Path, help='write the current result (defaults to the platform collector artifact)')
    args = parser.parse_args()
    if args.platform == 'ios' and not args.ios_device: parser.error('--ios-device is required')
    if args.redirect_probe and args.platform != 'ios': parser.error('--redirect-probe currently requires iOS; Android has native per-hop redirect tests')
    os.umask(0o077)
    os.environ['ARTEMIS_RN_DEVICE_PLATFORM'] = args.platform
    os.environ['ARTEMIS_RN_ANDROID_DEVICE'] = args.android_device
    if args.ios_device: os.environ['ARTEMIS_RN_IOS_DEVICE'] = args.ios_device
    options = SimpleNamespace(rum=args.rum, traces=args.traces, platforms=['react_native'],
        ios=ROOT / 'sdk/react-native/fixture/collector_runner.py', expected_events=9, expected_errors=2,
        runtime='React Native0.88.1 Hermes/Fabric release on ' + args.platform, runner_timeout=180, isolation_probe=True,
        redirect_probe=args.redirect_probe,
        extra_checks=['JS fetch through host-owned native transport to durable backend trace',
                      'identical native retry after committed response loss; no duplicate stored events'] +
                     (['generated context and route markers stripped on actual native redirect'] if args.redirect_probe else []))
    report = args.report or ROOT / ('artifacts/rum-native/react-native-' + args.platform + '-collector.json')
    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_text(json.dumps({'status': 'running', 'platform': args.platform, 'pilot': False}) + '\n')
    try:
        output = io.StringIO()
        with tempfile.TemporaryDirectory(prefix='artemis-rum-rn-') as temporary, redirect_stdout(output):
            run(options, Path(temporary))
        result = json.loads(output.getvalue())
        report.write_text(json.dumps(result, indent=2) + '\n')
        print(json.dumps(result, indent=2))
    except BaseException:
        report.write_text(json.dumps({'status': 'fail', 'platform': args.platform, 'pilot': False}) + '\n')
        raise
