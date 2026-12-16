#!/usr/bin/env python3
"""Run the built release apps and require their actual Hermes/Fabric JS audit result."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import time

ROOT = Path(__file__).resolve().parents[3]
FIXTURE = Path(__file__).resolve().parent
OUTPUT = ROOT / "artifacts/rum-native"
MARKER = "ARTEMIS_RN_FIXTURE "


def command(args, timeout=30):
    return subprocess.run(args, check=True, text=True, capture_output=True, timeout=timeout).stdout.strip()


def result(text):
    if "ARTEMIS_RN_FIXTURE_FAIL" in text:
        raise RuntimeError("React Native runtime audit failed; inspect the platform log")
    for line in text.splitlines():
        if MARKER in line:
            value = json.loads(line.split(MARKER, 1)[1])
            assert value["queuedBeforeReset"] >= 8
            assert value["sentBeforeReset"] == 0
            assert {key: item for key, item in value.items() if key not in ("queuedBeforeReset", "sentBeforeReset")} == {
                "platform": "react_native", "hermes": True, "fabric": True,
                "reactNavigation": True, "hermesRejections": True, "jsAnimationFrames": True, "consentRevoked": True}
            return value
    return None


def android(device):
    sdk = Path(os.environ.get("ANDROID_HOME", Path.home() / "Library/Android/sdk"))
    executable = shutil.which("adb") or str(sdk / "platform-tools/adb")
    adb = [executable, "-s", device]
    app = "com.artemisrumrnfixture"
    command(adb + ["install", "-r", str(FIXTURE / "android/app/build/outputs/apk/release/app-release.apk")])
    command(adb + ["shell", "am", "force-stop", app])
    try:
        command(adb + ["shell", "am", "start", "-W", "-n", app + "/.MainActivity"])
        pid = command(adb + ["shell", "pidof", app])
        assert pid.isdecimal()
        for _ in range(60):
            text = command(adb + ["logcat", "-d", "--pid=" + pid, "-v", "brief"])
            (OUTPUT / "react-native-android-runtime.log").write_text(text)
            if value := result(text):
                return value
            time.sleep(0.5)
        raise RuntimeError("Android app did not report a runtime audit")
    finally:
        command(adb + ["shell", "am", "force-stop", app])


def ios(device):
    devices = json.loads(command(["xcrun", "simctl", "list", "devices", "available", "--json"]))
    match = next((d for rows in devices["devices"].values() for d in rows if d["udid"] == device), None)
    if match is None:
        raise RuntimeError("Requested iOS simulator is unavailable")
    booted_here = match["state"] != "Booted"
    process = None
    try:
        if booted_here:
            command(["xcrun", "simctl", "boot", device])
        command(["xcrun", "simctl", "bootstatus", device, "-b"], timeout=120)
        command(["xcrun", "simctl", "install", device, str(FIXTURE / "ios/DerivedData/Build/Products/Release-iphonesimulator/ArtemisRumRNFixture.app")])
        log = OUTPUT / "react-native-ios-runtime.log"
        with log.open("w") as output:
            process = subprocess.Popen(["xcrun", "simctl", "launch", "--terminate-running-process", "--console",
                                        device, "org.reactjs.native.example.ArtemisRumRNFixture"], stdout=output, stderr=output)
            for _ in range(60):
                if value := result(log.read_text()):
                    return value
                if process.poll() is not None:
                    raise RuntimeError("iOS app stopped before reporting a runtime audit")
                time.sleep(0.5)
            raise RuntimeError("iOS app did not report a runtime audit")
    finally:
        if process is not None and process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
        if booted_here:
            command(["xcrun", "simctl", "shutdown", device])


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--platform", choices=["android", "ios", "both"], default="both")
    parser.add_argument("--android-device", default="emulator-5580")
    parser.add_argument("--ios-device")
    args = parser.parse_args()
    if args.platform != "android" and not args.ios_device:
        parser.error("--ios-device requires an available simulator UDID")
    OUTPUT.mkdir(parents=True, exist_ok=True)
    results = {}
    if args.platform != "ios":
        results["android"] = android(args.android_device)
    if args.platform != "android":
        results["ios"] = ios(args.ios_device)
    report = {"passed": True, "runtime_results": results, "transport": "offline native fixture", "pilot": False}
    (OUTPUT / "react-native-runtime.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report))
