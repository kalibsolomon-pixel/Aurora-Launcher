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

cargo build --release --frozen --target x86_64-pc-windows-msvc
strip target/x86_64-pc-windows-msvc/release/aurora-launcher.exe

mkdir -p dist

mv target/x86_64-pc-windows-msvc/release/aurora-launcher.exe dist/aurora-launcher.exe

CARGO_PACKAGER_VERSION="0.11.8"
if ! cargo packager --version 2>/dev/null | grep -Fq "$CARGO_PACKAGER_VERSION"; then
    cargo install --locked cargo-packager --version "$CARGO_PACKAGER_VERSION"
fi
env -u CARGO_PACKAGER_SIGN_PRIVATE_KEY cargo packager --config '{'\
'  "name": "aurora-launcher",'\
'  "outDir": "./dist",'\
'  "productName": "Aurora Launcher",'\
'  "version": "'"$version"'",'\
'  "identifier": "com.aurora.AuroraLauncher",'\
'  "resources": [],'\
'  "authors": ["SolomonTheWise"],'\
'  "binaries": [{ "path": "aurora-launcher.exe", "main": true }],'\
'  "icons": ["package/windows.ico"]'\
'}'

portable="Aurora.Launcher_${version}_x64-portable.exe"
mv -f dist/aurora-launcher.exe "dist/$portable"
mv -f dist/*_x64-setup.exe "dist/Aurora.Launcher_${version}_x64-setup.exe"

if [[ -n "$CARGO_PACKAGER_SIGN_PRIVATE_KEY" ]]; then
    if [[ -z "$GITHUB_REPOSITORY_URL" ]]; then
        echo "GITHUB_REPOSITORY_URL is required to write the update manifest"
        exit 1
    fi

    cargo packager signer sign "dist/$portable"

    echo "{
    \"version\": \"$version\",
    \"downloads\": {
        \"x86_64\": {
            \"executable\": {
                \"download\": \"$GITHUB_REPOSITORY_URL/releases/download/v$version/$portable\",
                \"size\": $(wc -c < "dist/$portable"),
                \"sha1\": \"$(sha1sum "dist/$portable" | cut -d ' ' -f 1)\",
                \"sig\": \"$(cat "dist/$portable.sig")\"
            }
        }
    }
}" > dist/update_manifest_windows.json

    rm dist/*.sig
fi
