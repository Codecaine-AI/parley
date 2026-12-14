#!/usr/bin/env bash
# Usage: verify-cleanup.sh PRIVATE_FIXTURE_DIR APP_CONTENTS
# All output is aggregate. Real dictation text stays in the private fixture directory.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUILD="${HOME}/kb-scratch/parley-cleanup-build/replay"
mkdir -p "${BUILD}/src/core"
cp "${ROOT}/tools/cleanup-replay/Cargo.toml" "${BUILD}/Cargo.toml"
cp "${ROOT}/tools/cleanup-replay/src/main.rs" "${BUILD}/src/main.rs"
cp "${ROOT}/src/features/dictate/cleanup/core/"*.rs "${BUILD}/src/core/"
cp "${ROOT}/src/features/dictate/cleanup/core/seams.json" "${BUILD}/src/core/"
cp "${ROOT}/src/features/dictate/cleanup/worker.rs" "${BUILD}/src/worker.rs"
cargo generate-lockfile --offline --manifest-path "${BUILD}/Cargo.toml"
taskpolicy -c utility cargo build -j 3 --release --offline --locked --manifest-path "${BUILD}/Cargo.toml"
PIN="$(shasum -a 256 "$2/Resources/Cleanup/v1/manifest.json" | cut -d ' ' -f 1)"
exec "${BUILD}/target/release/parley-cleanup-replay" "$1" "$2" "${PIN}"
