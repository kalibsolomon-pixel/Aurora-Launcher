#!/bin/bash
set -e

if [ -z "$1" ]; then
    echo "Missing version argument"
    exit 1
fi

version=${1#v}
export PANDORA_RELEASE_VERSION=$version

if [[ "${REQUIRE_SIGNING:-0}" == "1" ]]; then
    if [[ -z "$CARGO_PACKAGER_SIGN_PRIVATE_KEY" || -z "$PANDORA_UPDATE_PUBKEY" ]]; then
        echo "CARGO_PACKAGER_SIGN_PRIVATE_KEY and PANDORA_UPDATE_PUBKEY are required when REQUIRE_SIGNING=1"
        exit 1
    fi
fi

sudo apt-get update --yes && sudo apt-get install --yes libssl-dev libdbus-1-dev libx11-xcb1 libxkbcommon-x11-dev pkg-config libseccomp-dev libfontconfig-dev libudev-dev
cargo build --release --frozen --target x86_64-unknown-linux-gnu
strip target/x86_64-unknown-linux-gnu/release/aurora-launcher
mkdir -p dist
mv target/x86_64-unknown-linux-gnu/release/aurora-launcher dist/AuroraLauncher-Linux-x86_64

CARGO_PACKAGER_VERSION="0.11.8"
if ! cargo packager --version 2>/dev/null | grep -Fq "$CARGO_PACKAGER_VERSION"; then
    cargo install --locked cargo-packager --version "$CARGO_PACKAGER_VERSION"
fi
package() {
    env -u CARGO_PACKAGER_SIGN_PRIVATE_KEY cargo packager -vv --config '{'\
'  "name": "aurora-launcher",'\
'  "outDir": "./dist",'\
'  "formats": ["deb", "appimage"],'\
'  "productName": "Aurora Launcher",'\
'  "version": "'"$version"'",'\
'  "identifier": "com.aurora.AuroraLauncher",'\
'  "resources": [],'\
'  "authors": ["SolomonTheWise"],'\
'  "binaries": [{ "path": "AuroraLauncher-Linux-x86_64", "main": true }],'\
'  "icons": ["package/windows_icons/icon_16x16.png", "package/windows_icons/icon_32x32.png", "package/windows_icons/icon_48x48.png", "package/windows_icons/icon_256x256.png"]'\
'}'
}

# appimagetool rejects an AppDir whose AppRun is not world-executable, and cargo-packager caches AppRun with
# mode 0744. The first run downloads it, so fix its mode and package again.
if ! package; then
    chmod a+rx "$HOME"/.cache/.cargo-packager/AppImage/AppRun-*
    package
fi

mv -f dist/AuroraLauncher-Linux-x86_64 dist/AuroraLauncher-Linux-x86_64-Portable
mv -f 'dist/AuroraLauncher-Linux-x86_64_'$version'_x86_64.AppImage' dist/AuroraLauncher-Linux-x86_64.AppImage

if [[ -n "$CARGO_PACKAGER_SIGN_PRIVATE_KEY" ]]; then
    if [[ -z "$GITHUB_REPOSITORY_URL" ]]; then
        echo "GITHUB_REPOSITORY_URL is required to write the update manifest"
        exit 1
    fi

    cargo packager signer sign dist/AuroraLauncher-Linux-x86_64-Portable
    cargo packager signer sign dist/AuroraLauncher-Linux-x86_64.AppImage

    echo "{
    \"version\": \"$version\",
    \"downloads\": {
        \"x86_64\": {
            \"executable\": {
                \"download\": \"$GITHUB_REPOSITORY_URL/releases/download/v$version/AuroraLauncher-Linux-x86_64-Portable\",
                \"size\": $(wc -c < dist/AuroraLauncher-Linux-x86_64-Portable),
                \"sha1\": \"$(sha1sum dist/AuroraLauncher-Linux-x86_64-Portable | cut -d ' ' -f 1)\",
                \"sig\": \"$(cat dist/AuroraLauncher-Linux-x86_64-Portable.sig)\"
            },
            \"appimage\": {
                \"download\": \"$GITHUB_REPOSITORY_URL/releases/download/v$version/AuroraLauncher-Linux-x86_64.AppImage\",
                \"size\": $(wc -c < dist/AuroraLauncher-Linux-x86_64.AppImage),
                \"sha1\": \"$(sha1sum dist/AuroraLauncher-Linux-x86_64.AppImage | cut -d ' ' -f 1)\",
                \"sig\": \"$(cat dist/AuroraLauncher-Linux-x86_64.AppImage.sig)\"
            }
        }
    }
}" > dist/update_manifest_linux.json

    rm dist/*.sig
fi
