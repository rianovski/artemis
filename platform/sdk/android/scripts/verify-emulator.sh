#!/usr/bin/env bash
set -euo pipefail
artemis_android_root="$(cd "$(dirname "$0")/.." && pwd)"
artemis_android_adb="${ARTEMIS_ANDROID_ADB:-adb}"
artemis_android_serial="${ARTEMIS_ANDROID_SERIAL:?Set ARTEMIS_ANDROID_SERIAL to an already running internal emulator}"
artemis_android_logs="$artemis_android_root/lifecycle/build/process-spool-results"
mkdir -p "$artemis_android_logs"
ANDROID_SERIAL="$artemis_android_serial" "$artemis_android_root/gradlew" -p "$artemis_android_root" :core:test :okhttp:test :lifecycle:assembleRelease :lifecycle:lintRelease :lifecycle:connectedDebugAndroidTest :device-fixture:assembleRelease :device-fixture:connectedDebugAndroidTest :collector-fixture:installDist
"$artemis_android_adb" -s "$artemis_android_serial" install -r "$artemis_android_root/lifecycle/build/outputs/apk/androidTest/debug/lifecycle-debug-androidTest.apk"
"$artemis_android_adb" -s "$artemis_android_serial" shell am instrument -w -e class io.artemis.rum.android.ProcessSpoolTest -e spool_mode seed io.artemis.rum.android.test/androidx.test.runner.AndroidJUnitRunner | tee "$artemis_android_logs/seed.txt"
rg -q '^OK \(1 test\)' "$artemis_android_logs/seed.txt"
"$artemis_android_adb" -s "$artemis_android_serial" shell am force-stop io.artemis.rum.android.test
"$artemis_android_adb" -s "$artemis_android_serial" shell am instrument -w -e class io.artemis.rum.android.ProcessSpoolTest -e spool_mode recover io.artemis.rum.android.test/androidx.test.runner.AndroidJUnitRunner | tee "$artemis_android_logs/recover.txt"
rg -q '^OK \(1 test\)' "$artemis_android_logs/recover.txt"
