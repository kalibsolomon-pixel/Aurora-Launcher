#!/bin/bash
set -e

if [ -z "$1" ]; then
    echo "Missing version argument"
    exit 1
fi

version=${1#v}
export PANDORA_RELEASE_VERSION=$version

cargo build --release --frozen --target aarch64-apple-darwin
cargo build --release --frozen --target x86_64-apple-darwin

strip target/aarch64-apple-darwin/release/aurora-launcher
strip target/x86_64-apple-darwin/release/aurora-launcher

mkdir -p dist

lipo -create -output dist/AuroraLauncher-macOS-Universal target/x86_64-apple-darwin/release/aurora-launcher target/aarch64-apple-darwin/release/aurora-launcher

cargo install cargo-packager
env -u CARGO_PACKAGER_SIGN_PRIVATE_KEY cargo packager --config '{'\
'  "name": "aurora-launcher",'\
'  "outDir": "./dist",'\
'  "formats": ["dmg", "app"],'\
'  "productName": "AuroraLauncher",'\
'  "version": "'"$version"'",'\
'  "identifier": "com.aurora.AuroraLauncher",'\
'  "resources": [],'\
'  "authors": ["SolomonTheWise"],'\
'  "binaries": [{ "path": "AuroraLauncher-macOS-Universal", "main": true }],'\
'  "icons": ["package/mac.icns"],'\
'  "macos": {"entitlements": "package/mac/entitlements.plist", "infoPlistPath": "package/mac/Info.plist"}'\
'}'

mv -f dist/AuroraLauncher-macOS-Universal dist/AuroraLauncher-macOS-Universal-Portable
mv -f dist/AuroraLauncher*.dmg dist/AuroraLauncher.dmg
tar -czf dist/AuroraLauncher.app.tar.gz -C dist AuroraLauncher.app
rm -r dist/AuroraLauncher.app

if [[ -n "$CARGO_PACKAGER_SIGN_PRIVATE_KEY" ]]; then
    if [[ -z "$GITHUB_REPOSITORY_URL" ]]; then
        echo "GITHUB_REPOSITORY_URL is required to write the update manifest"
        exit 1
    fi

    cargo packager signer sign dist/AuroraLauncher-macOS-Universal-Portable
    cargo packager signer sign dist/AuroraLauncher.dmg
    cargo packager signer sign dist/AuroraLauncher.app.tar.gz

    echo "{
    \"version\": \"$version\",
    \"downloads\": {
        \"universal\": {
            \"executable\": {
                \"download\": \"$GITHUB_REPOSITORY_URL/releases/download/v$version/AuroraLauncher-macOS-Universal-Portable\",
                \"size\": $(wc -c < dist/AuroraLauncher-macOS-Universal-Portable),
                \"sha1\": \"$(sha1sum dist/AuroraLauncher-macOS-Universal-Portable | cut -d ' ' -f 1)\",
                \"sig\": \"$(cat dist/AuroraLauncher-macOS-Universal-Portable.sig)\"
            },
            \"app\": {
                \"download\": \"$GITHUB_REPOSITORY_URL/releases/download/v$version/AuroraLauncher.app.tar.gz\",
                \"size\": $(wc -c < dist/AuroraLauncher.app.tar.gz),
                \"sha1\": \"$(sha1sum dist/AuroraLauncher.app.tar.gz | cut -d ' ' -f 1)\",
                \"sig\": \"$(cat dist/AuroraLauncher.app.tar.gz.sig)\"
            }
        }
    }
}" > dist/update_manifest_macos.json

    rm dist/*.sig
fi
