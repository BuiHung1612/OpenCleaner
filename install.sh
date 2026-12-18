#!/bin/sh
# Install or update OpenCleaner from a signed macOS release:
#
#   curl -fsSL https://raw.githubusercontent.com/BuiHung1612/OpenCleaner/main/install.sh | sh
#
#   ... | sh -s -- --mcp        also install the read-only agent server
#   ... | sh -s -- --mcp-only   only install the agent server
set -eu

REPO="BuiHung1612/OpenCleaner"
RELEASE="https://github.com/$REPO/releases/latest/download"
# Public fingerprint from the official release signing certificate. Keep this pin in
# source, not in the downloaded release. A certificate rotation needs an installer update.
PUBLISHER='certificate leaf = H"b3c3220a77757310f2d1dbae37de039457dbc612"'

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

verify_app() {
    if [ ! -d "$1" ] || [ -L "$1" ] ||
       ! codesign --verify --deep --strict -R "=identifier \"io.github.opencleaner\" and $PUBLISHER" "$1"; then
        fail "OpenCleaner.app did not pass the publisher/signature check; it was not installed."
    fi
}

verify_oce() {
    if [ ! -f "$1" ] || [ -L "$1" ] ||
       ! codesign --verify --strict -R "=identifier \"oce-macos\" and $PUBLISHER" "$1"; then
        fail "oce did not pass the publisher/signature check; it was not installed."
    fi
}

[ "$(uname -s)" = Darwin ] || fail "OpenCleaner for macOS only; on Windows use https://github.com/$REPO/releases"
# CI uses the exact installer trust check against the final, signed release files.
if [ "${1:-}" = --verify-release ]; then
    [ "$#" = 3 ] || fail "usage: install.sh --verify-release APP OCE"
    verify_app "$2"
    verify_oce "$3"
    exit
fi

APP_INSTALL=1
MCP=0
for arg in "$@"; do
    case $arg in
        --mcp) MCP=1 ;;
        --mcp-only) MCP=1; APP_INSTALL=0 ;;
        *) fail "usage: install.sh [--mcp | --mcp-only]" ;;
    esac
done

DEST="${OPENCLEANER_DIR:-/Applications}"
APP="$DEST/OpenCleaner.app"
TMP=$(mktemp -d)
MOUNT="$TMP/mount"
MOUNTED=0
STAGE=""
KEEP_STAGE=0

cleanup() {
    if [ -n "$STAGE" ] && [ "$KEEP_STAGE" = 0 ]; then
        rm -rf -- "$STAGE"
    fi
    if { [ "$MOUNTED" = 0 ] && [ ! -e "$MOUNT" ]; } || hdiutil detach -quiet "$MOUNT"; then
        rm -rf -- "$TMP"
    else
        printf 'Could not detach the installer image; kept %s.\n' "$TMP" >&2
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

stage_in() {
    case "$1" in
        /*) ;;
        *) fail "The install directory must be an absolute path." ;;
    esac
    mkdir -p -- "$1"
    # A sibling stage keeps the rename on one filesystem. mktemp creates it exclusively.
    STAGE=$(mktemp -d "$1/.opencleaner-install.XXXXXX")
    KEEP_STAGE=0
}

# Darwin's RENAME_SWAP exchanges both names atomically. RENAME_EXCL installs without
# overwriting anything that appeared while we copied. Both leave the old app alone on
# failure, including when a filesystem does not implement atomic exchange.
commit_stage() {
    [ ! -L "$2" ] || fail "Will not replace a symlink: $2"
    mode=4 # RENAME_EXCL
    if [ -e "$2" ]; then
        case "$3" in
            app) [ -d "$2" ] || fail "Will not replace an unexpected item: $2" ;;
            cli) [ -f "$2" ] || fail "Will not replace an unexpected item: $2" ;;
        esac
        mode=2 # RENAME_SWAP
        KEEP_STAGE=1 # A signal just after the swap must not delete the previous version.
    fi
    osascript -l JavaScript -e '
        function run(argv) {
            ObjC.bindFunction("renamex_np", ["int", ["char *", "char *", "unsigned int"]]);
            if ($.renamex_np(argv[0], argv[1], Number(argv[2])) !== 0) {
                throw Error("Could not atomically install into " + argv[1]);
            }
        }' "$1" "$2" "$mode" || {
            if [ "$KEEP_STAGE" = 1 ]; then
                printf 'Install did not finish. The original or staged copy is still at %s.\n' "$1" >&2
            fi
            fail "The install could not complete without an atomic rename."
        }
}

finish_stage() {
    # After a successful exchange, the original is still present under the staged name.
    if [ "$KEEP_STAGE" = 1 ]; then
        if osascript -l JavaScript -e '
            function run(argv) {
                ObjC.import("Foundation");
                const item = $.NSURL.fileURLWithPath(argv[0]);
                if (!$.NSFileManager.defaultManager.trashItemAtURLResultingItemURLError(item, null, null)) {
                    throw Error("The old version could not be moved to the Trash");
                }
            }' "$1"; then
            KEEP_STAGE=0
        else
            printf 'Kept the previous version at %s.\n' "$1" >&2
        fi
    fi
    if [ "$KEEP_STAGE" = 0 ]; then
        rmdir -- "$STAGE"
    fi
    STAGE=""
}

download() {
    curl -fL --proto '=https' --proto-redir '=https' --progress-bar -o "$2" "$RELEASE/$1"
}

if [ "$APP_INSTALL" = 1 ]; then
    echo "Downloading OpenCleaner…"
    download OpenCleaner.dmg "$TMP/OpenCleaner.dmg"
    hdiutil attach -quiet -nobrowse -readonly -noautoopen -mountpoint "$MOUNT" "$TMP/OpenCleaner.dmg"
    MOUNTED=1

    NEW="$MOUNT/OpenCleaner.app"
    verify_app "$NEW"
    stage_in "$DEST"
    STAGED_APP="$STAGE/OpenCleaner.app"
    ditto "$NEW" "$STAGED_APP"
    verify_app "$STAGED_APP"
    VERSION=$(defaults read "$STAGED_APP/Contents/Info.plist" CFBundleShortVersionString)

    if [ -d "$APP" ] && [ ! -L "$APP" ]; then
        osascript -e 'if application id "io.github.opencleaner" is running then tell application id "io.github.opencleaner" to quit' >/dev/null 2>&1 || true
    fi
    commit_stage "$STAGED_APP" "$APP" app
    finish_stage "$STAGED_APP"
    echo "OpenCleaner $VERSION is in $DEST."
    [ -n "${OPENCLEANER_DIR:-}" ] || open "$APP"
fi

if [ "$MCP" = 1 ]; then
    BIN="${OPENCLEANER_BIN:-$HOME/.opencleaner/bin}"
    echo "Downloading oce…"
    download oce-macos "$TMP/oce"
    stage_in "$BIN"
    STAGED_OCE="$STAGE/oce"
    cp "$TMP/oce" "$STAGED_OCE"
    chmod +x "$STAGED_OCE"
    verify_oce "$STAGED_OCE"
    commit_stage "$STAGED_OCE" "$BIN/oce" cli
    finish_stage "$STAGED_OCE"
    echo "oce is in $BIN."
    "$BIN/oce" mcp install
fi
