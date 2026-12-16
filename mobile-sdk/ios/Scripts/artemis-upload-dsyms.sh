#!/bin/sh
# Artemis Mobile: uploads a release build's dSYMs to Artemis Insight with the
# app's key (ArtemisAppKey in Info.plist), so crash stacks read with function,
# file and line. Add it as the target's last Run Script build phase:
#
#   "${BUILD_DIR%/Build/*}/SourcePackages/checkouts/artemis-mobile-ios/Scripts/artemis-upload-dsyms.sh"
#
# with input file
#
#   ${DWARF_DSYM_FOLDER_PATH}/${DWARF_DSYM_FILE_NAME}/Contents/Resources/DWARF/${EXECUTABLE_NAME}
#
# so Xcode runs it once the dSYM is written. It never fails the build: a
# problem is a warning. Debug builds are skipped (ARTEMIS_UPLOAD_DEBUG=YES
# uploads them too). ARTEMIS_SYMBOLS_URL moves the address.

warn() {
    echo "warning: Artemis: $*"
    exit 0
}

if [ "${CONFIGURATION:-}" = "Debug" ] && [ "${ARTEMIS_UPLOAD_DEBUG:-NO}" != "YES" ]; then
    exit 0
fi
if [ "${DEBUG_INFORMATION_FORMAT:-}" != "dwarf-with-dsym" ]; then
    warn "no dSYM is made for ${CONFIGURATION:-this build}: set Debug Information Format to DWARF with dSYM File"
fi

PLIST="${TARGET_BUILD_DIR:-}/${INFOPLIST_PATH:-}"
KEY=$(/usr/libexec/PlistBuddy -c "Print :ArtemisAppKey" "$PLIST" 2>/dev/null)
case "$KEY" in
    aem_*) ;;
    *) warn "no ArtemisAppKey in Info.plist; dSYMs not uploaded" ;;
esac

DSYM="${DWARF_DSYM_FOLDER_PATH:-}/${DWARF_DSYM_FILE_NAME:-}"
DWARF="$DSYM/Contents/Resources/DWARF/${EXECUTABLE_NAME:-}"
# Without the input file above Xcode may run this before dsymutil finishes.
waited=0
while [ ! -s "$DWARF" ] && [ "$waited" -lt 60 ]; do
    sleep 1
    waited=$((waited + 1))
done
[ -s "$DWARF" ] || warn "no dSYM at $DSYM; dSYMs not uploaded"

# The build id the app sends (ArtemisBuild) when it has one; otherwise the
# binary's UUID, which every crash stack names.
BUILD=$(/usr/libexec/PlistBuddy -c "Print :ArtemisBuild" "$PLIST" 2>/dev/null)
case "$BUILD" in
    "" | *'$'* | *[!A-Za-z0-9._-]*)
        BUILD=$(xcrun dwarfdump --uuid "$DWARF" 2>/dev/null | awk 'NR==1 {print $2}' | tr -d '-')
        ;;
esac
[ -n "$BUILD" ] || warn "could not read the binary's UUID; dSYMs not uploaded"

ZIP=$(mktemp -t artemis-dsyms).zip
trap 'rm -f "$ZIP"' EXIT
# Every dSYM of the build: the app's, its extensions' and embedded frameworks'.
(cd "$DWARF_DSYM_FOLDER_PATH" && /usr/bin/zip -qry "$ZIP" ./*.dSYM) || warn "could not pack the dSYMs"

URL="${ARTEMIS_SYMBOLS_URL:-https://console.example.com/api/public/artemis/mobile/symbols}"
STATUS=$(/usr/bin/curl -sS -o /dev/null -w '%{http_code}' --max-time 600 \
    -H "X-Artemis-App-Key: $KEY" -H "Content-Type: application/zip" -H "User-Agent: artemis-mobile-ios" \
    --data-binary "@$ZIP" "$URL?type=dsym&build=$BUILD" 2>&1)
if [ "$STATUS" = "201" ]; then
    echo "Artemis: dSYMs of build $BUILD uploaded"
else
    warn "dSYMs not uploaded (HTTP $STATUS); crash stacks of this build keep their addresses"
fi
exit 0
