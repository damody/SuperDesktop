#!/usr/bin/env bash
# cargo wrapper for Linux builds of SuperDesktop.
#
# explorer-i18n comes from the parent SuperExplorer checkout (../crates). When
# SuperDesktop is cloned on its own, a sparse SuperExplorer checkout is kept in
# $SD_HOST and the workspace is addressed through a symlink inside it. The
# vendor directory is replaced by the copy from prepare-vendor.sh.
#
#   scripts/linux/cargo.sh check --workspace --all-targets
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
host="${SD_HOST:-$repo/../SuperDesktop-host}"
host="$(mkdir -p "$host" && cd "$host" && pwd)"

if [ -f "$repo/../crates/explorer-i18n/Cargo.toml" ]; then
    manifest="$repo/Cargo.toml"
else
    if [ ! -f "$host/se/crates/explorer-i18n/Cargo.toml" ]; then
        rm -rf "$host/se"
        git clone --quiet --filter=blob:none --no-checkout --depth 1 \
            "${SD_SUPEREXPLORER_URL:-git@github.com:damody/SuperExplorer.git}" "$host/se"
        git -C "$host/se" sparse-checkout set --no-cone /Cargo.toml /crates/explorer-i18n/
        git -C "$host/se" checkout --quiet
    fi
    ln -sfn "$repo" "$host/se/SuperDesktop"
    manifest="$host/se/SuperDesktop/Cargo.toml"
fi

vendor="$host/vendor-linux"
if [ ! -d "$vendor" ] || [ -n "$(find "$repo/vendor" -maxdepth 1 -newer "$vendor" -print -quit)" ]; then
    SD_VENDOR="$vendor" "$repo/scripts/linux/prepare-vendor.sh" >&2
fi

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$host/target}"
cd "$repo"
sub="$1"; shift
exec cargo "$sub" --manifest-path "$manifest" --offline \
    --config "source.vendored-sources.directory=\"$vendor\"" "$@"
