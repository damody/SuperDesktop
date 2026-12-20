#!/usr/bin/env bash
# Builds the GUI smoke-test helpers (not workspace members) from the vendored
# sources: fake-systemd (systemd stand-in for headless GNOME Wayland), xwd2png
# (converts xwd captures) and sni-fixture (a tray item). Binaries land in
# $SD_HOST/tools-target.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
host="${SD_HOST:-$here/../../../../SuperDesktop-host}"
vendor="${SD_VENDOR:-$host/vendor-linux}"
for tool in fake-systemd xwd2png sni-fixture; do
    cargo build --release --offline --manifest-path "$here/$tool/Cargo.toml" \
        --target-dir "$host/tools-target" \
        --config 'source.crates-io.replace-with="vendored"' \
        --config "source.vendored.directory=\"$vendor\"" "$@"
done
echo "built: $host/tools-target/release/{fake-systemd,xwd2png,sni-fixture}"
