#!/usr/bin/env python3
"""Validate Flutter/native ownership against real HTTPS collector and backend trace storage."""
import argparse
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'tests/integration'))
from rum_native import run

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', choices=['android', 'ios'], required=True)
    parser.add_argument('--android-device', default='emulator-5580')
    parser.add_argument('--ios-device')
    parser.add_argument('--transport', choices=['native', 'http', 'dio'], default='native')
    args = parser.parse_args()
    if args.platform == 'ios' and not args.ios_device: parser.error('--ios-device required')
    os.umask(0o077)
    os.environ['ARTEMIS_FLUTTER_TRACE_TRANSPORT'] = args.transport
    os.environ['ARTEMIS_FLUTTER_DEVICE_PLATFORM'] = args.platform
    os.environ['ARTEMIS_FLUTTER_ANDROID_DEVICE'] = args.android_device
    if args.ios_device: os.environ['ARTEMIS_FLUTTER_IOS_DEVICE'] = args.ios_device
    options = SimpleNamespace(rum=ROOT / 'target/debug/artemis-rum', traces=ROOT / 'target/debug/artemis-traces',
        platforms=['flutter'], ios=Path(__file__).with_name('runtime_check.py'), expected_events=5, expected_errors=1,
        isolation_probe=True, redirect_probe=args.transport != 'native',
        extra_checks=['identical immutable retry after committed response loss', 'explicit project-scope probe'] + (['Dart ' + args.transport + ' redirect removes distributed trace context'] if args.transport != 'native' else []),
        runtime='Flutter3.50.1/Dart3.14 ' + args.transport + ' fixture on ' + args.platform, runner_timeout=180)
    with tempfile.TemporaryDirectory(prefix='artemis-flutter-collector-') as temporary:
        run(options, Path(temporary))
