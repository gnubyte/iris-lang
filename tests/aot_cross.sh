#!/usr/bin/env bash
# Cross-compile every test program ahead of time for another platform, then
# check the binaries on that platform.
#
#   on the build machine:   tests/aot_cross.sh build <iris> <rust target triple> <out dir>
#   on the target machine:  tests/aot_cross.sh check <out dir>
#
# Example (Windows host, Linux binaries checked inside WSL):
#   tests/aot_cross.sh build target/release/iris.exe x86_64-unknown-linux-musl /tmp/iris-linux
#   wsl -- bash tests/aot_cross.sh check /tmp/iris-linux
#
# `build` copies the expected outputs next to the binaries, so `check` needs
# nothing but the out dir: run/ programs must print their .out file, trap/
# programs must exit with code 2 and the expected text.
set -u
mode="${1:-}"
HERE="$(cd "$(dirname "$0")" && pwd)"

if [ "$mode" == "build" ]; then
    IRIS="$2"; TRIPLE="$3"; OUT="$4"
    mkdir -p "$OUT/run" "$OUT/trap"
    export IRIS_QUIET=1
    built=0; failed=0
    for kind in run trap; do
        for f in "$HERE/$kind"/*.iris; do
            name="$(basename "$f" .iris)"
            case "$name" in browser_*) continue ;; esac
            if "$IRIS" build "$f" --aot --frozen --rust-target "$TRIPLE" -o "$OUT/$kind/$name" > "$OUT/$kind/$name.build" 2>&1; then
                built=$((built + 1))
                if [ "$kind" == "run" ]; then tr -d '\r' < "${f%.iris}.out" > "$OUT/run/$name.out"; fi
                if [ "$kind" == "trap" ]; then grep -m1 '^# expect-trap:' "$f" | sed 's/^# expect-trap:[ ]*//' | tr -d '\r' > "$OUT/trap/$name.expect"; fi
            else
                failed=$((failed + 1)); echo "BUILD FAIL $kind/$name"; tail -5 "$OUT/$kind/$name.build"
            fi
        done
    done
    echo "$built built, $failed failed for $TRIPLE"
    [ $failed -eq 0 ]
elif [ "$mode" == "check" ]; then
    OUT="$2"
    export IRIS_QUIET=1 IRIS_SEED=42
    pass=0; fail=0
    for exe in "$OUT"/run/*.out; do
        name="$(basename "$exe" .out)"
        chmod +x "$OUT/run/$name" 2>/dev/null
        got="$("$OUT/run/$name" 2>/tmp/iris-cross-err | tr -d '\r')"
        if [ "$got" == "$(cat "$OUT/run/$name.out")" ]; then pass=$((pass + 1)); else fail=$((fail + 1)); echo "FAIL run/$name"; head -3 /tmp/iris-cross-err; diff <(echo "$got") "$OUT/run/$name.out" | head -6; fi
    done
    for exp in "$OUT"/trap/*.expect; do
        name="$(basename "$exp" .expect)"
        chmod +x "$OUT/trap/$name" 2>/dev/null
        err="$("$OUT/trap/$name" 2>&1 >/dev/null)"
        code=$?
        want="$(cat "$exp")"
        if [ $code -eq 2 ] && [[ "$err" == *"$want"* ]]; then pass=$((pass + 1)); else fail=$((fail + 1)); echo "FAIL trap/$name: exit $code, wanted 2 with: $want"; echo "$err" | head -3; fi
    done
    echo "$pass passed, $fail failed  (compiled programs on $(uname -sm))"
    [ $fail -eq 0 ]
else
    sed -n '2,13p' "$0"
    exit 64
fi
