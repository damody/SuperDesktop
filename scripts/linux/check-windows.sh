#!/usr/bin/env bash
# Type-checks the Windows target from Linux (no MSVC, nothing is linked).
#
# Build scripts that compile C/assembly for the Windows target (psm,
# embed-resource) cannot run without MSVC or clang-cl. `cargo check` never
# links, so a stand-in compiler that only creates the requested output file is
# enough to let those build scripts finish.
#
#   scripts/linux/check-windows.sh [extra cargo check args]
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
stub="${SD_HOST:-$repo/../SuperDesktop-host}/windows-stub-cc"
mkdir -p "$stub"
cat > "$stub/cc" <<'STUB'
#!/usr/bin/env bash
# Creates each -o/-Fo output (empty) and succeeds.
out=""
for arg in "$@"; do
    case "$arg" in
        -Fo*) out="${arg#-Fo}" ;;
        -o) next=1; continue ;;
    esac
    if [[ "${next:-0}" == 1 ]]; then out="$arg"; next=0; fi
done
[[ -n "$out" ]] && : > "$out"
exit 0
STUB
cat > "$stub/ar" <<'STUB'
#!/usr/bin/env bash
# Writes an empty archive to the -out: (lib.exe style) or first .a/.lib argument.
for arg in "$@"; do
    case "$arg" in
        -out:*|/out:*) printf '!<arch>\n' > "${arg#*:}"; exit 0 ;;
        *.a|*.lib) printf '!<arch>\n' > "$arg"; exit 0 ;;
    esac
done
exit 0
STUB
cat > "$stub/rc" <<'STUB'
#!/usr/bin/env bash
# Poses as llvm-rc for embed-resource and writes an empty /fo output.
if [[ "$1" == "-V" || "$1" == "/?" ]]; then
    echo "OVERVIEW: LLVM Resource Converter (no-preprocess stand-in)"
    exit 0
fi
while [[ $# -gt 0 ]]; do
    if [[ "$1" == "/fo" || "$1" == "-fo" ]]; then : > "$2"; exit 0; fi
    shift
done
exit 0
STUB
chmod +x "$stub/cc" "$stub/ar" "$stub/rc"
export CC_x86_64_pc_windows_msvc="$stub/cc"
export AR_x86_64_pc_windows_msvc="$stub/ar"
export RC_x86_64_pc_windows_msvc="$stub/rc"
# Some build scripts call `llvm-rc.exe` directly from PATH. Only that name goes
# on PATH: a `cc` there would replace the host linker for build scripts.
mkdir -p "$stub/path"
ln -sfn "$stub/rc" "$stub/path/llvm-rc.exe"
rm -f "$stub/llvm-rc.exe"
export PATH="$stub/path:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${SD_HOST:-$repo/../SuperDesktop-host}/target-windows}"
exec "$repo/scripts/linux/cargo.sh" check --workspace --all-targets --target x86_64-pc-windows-msvc "$@"
