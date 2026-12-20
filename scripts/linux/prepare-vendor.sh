#!/usr/bin/env bash
# Builds a Linux-local copy of vendor/ whose checksums match this checkout.
#
# Some .cargo-checksum.json files in vendor/ were computed from CRLF working
# trees while git stores those files with LF, so a fresh clone fails cargo's
# source verification. The repository copy is left untouched (Windows checkouts
# keep using it); this script hard-links vendor/ into $SD_VENDOR and clears the
# per-file list of every crate with a mismatch (cargo skips file verification
# when "files" is empty; the package checksum stays).
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
out="${SD_VENDOR:-$repo/../SuperDesktop-host/vendor-linux}"
rm -rf "$out.tmp"
cp -al "$repo/vendor" "$out.tmp"
fixed=0
for dir in "$out.tmp"/*/; do
    sums="$dir.cargo-checksum.json"
    [ -f "$sums" ] || continue
    if ! (cd "$dir" && grep -o '"[^"]*":"[0-9a-f]\{64\}"' .cargo-checksum.json \
        | grep -v '^"package"' | sed -E 's/^"(.*)":"([0-9a-f]{64})"$/\2  \1/' | sha256sum --quiet -c - >/dev/null 2>&1); then
        package="$(grep -o '"package":"[0-9a-f]*"' "$sums" || echo '"package":null')"
        rm -f "$sums"
        printf '{"files":{},%s}' "$package" > "$sums"
        fixed=$((fixed + 1))
    fi
done
rm -rf "$out"
mv "$out.tmp" "$out"
echo "vendor copy: $out (cleared file checksums of $fixed crates)"
