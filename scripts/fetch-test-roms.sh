#!/usr/bin/env bash
# Download the test ROMs into test-roms/<console>/ (git-ignored), for every
# console, or the ones named: fetch-test-roms.sh [gb|nes|snes|ps1|n64|sms|genesis|gba]...
# pack-test-roms.sh makes the archives, and says where the ROMs are from.
set -euo pipefail
cd "$(dirname "$0")/.."
host=https://test-roms.8bitattic.com

# Each console's archive: its version and SHA-256.
archives='
gb 1 0624e229936e6453b72fb43661c684b2ad62aa28d03f4a1aee2e33801e0fd947
nes 1 6121ebf6c3c08c9fdbc9279499f362e3d843b5d51a917196a82e93b27d45b524
snes 1 3153378bc3f50ca0ed2fc045db4b5c5ba1059f15898ab7f10b3fcc35c34bc7c2
ps1 3 972589685811f730484729bd604196e15ba77b70e89ae08b2f7fba93f4148f52
n64 1 284e3053d2bec0481ce61d291035b3c896126d3c3a4789c29e17e22530229ce8
sms 1 8327eed544f6c43bf6f95fad04a63adde0949ffde6e36073efd78259b4f85c2b
genesis 1 41915a6fd3c5913345e830da84046d1e54e1f1f77c1c995b03361f2a0ca530da
gba 2 0977ff83506fc60ece9a4fb4f84a44ab79ced6d93c5bd962d20b27d646d5d2d7
'

[ $# -gt 0 ] || set -- gb nes snes ps1 n64 sms genesis gba
mkdir -p test-roms
for console; do
    read -r version sha256 < <(sed -n "s/^$console //p" <<< "$archives") || {
        echo "no test ROMs for $console" >&2
        exit 2
    }
    archive=test-roms/$console.tar.gz
    # Six retries wait about a minute in all, for a server that is briefly down.
    curl -fsSL --retry 6 --retry-connrefused -o "$archive" "$host/$console/roms-v$version.tar.gz"
    sha256sum --quiet -c <<< "$sha256  $archive"
    rm -rf "test-roms/$console"
    tar -xzf "$archive" -C test-roms
    rm "$archive"
    echo "$console test ROMs in test-roms/$console"
done
