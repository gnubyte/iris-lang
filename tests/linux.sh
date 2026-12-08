#!/usr/bin/env bash
# Run the end-to-end test programs with a given iris binary, without cargo.
# Used to exercise a cross-compiled binary on a machine that has no Rust toolchain:
#
#   cargo build --release --bin iris --target x86_64-unknown-linux-musl   (on the build machine)
#   tests/linux.sh path/to/iris                                           (on the Linux machine)
#
# Mirrors tests/suite.rs: run/ must print the .out file, trap/ must exit 2 with the
# expected text, errors/ must report exactly the expected codes, live/ runs the provider
# code against fake model servers, fix/ must repair the Python-flavoured file.
set -u
IRIS="$(realpath "$1")"
HERE="$(cd "$(dirname "$0")" && pwd)"
export IRIS_QUIET=1 IRIS_SEED=42
unset IRIS_PROVIDER IRIS_MODEL OPENAI_API_KEY OPENAI_BASE_URL ANTHROPIC_BASE_URL ANTHROPIC_AUTH_TOKEN
pass=0
fail=0
ok() { pass=$((pass + 1)); }
bad() { fail=$((fail + 1)); echo "FAIL $1"; shift; printf '     %s\n' "$@"; }

for f in "$HERE"/run/*.iris; do
    name="$(basename "$f")"
    case "$name" in browser_*) [ -z "${IRIS_TEST_BROWSER:-}" ] && continue ;; esac
    got="$("$IRIS" run "$f" --frozen 2>/tmp/iris-err | tr -d '\r')"
    code=$?
    want="$(tr -d '\r' < "${f%.iris}.out")"
    if [ "$got" == "$want" ]; then ok; else bad "run/$name" "exit code $code" "$(head -3 /tmp/iris-err)" "$(diff <(echo "$got") <(echo "$want") | head -6)"; fi
done

for f in "$HERE"/live/*.iris; do
    name="$(basename "$f")"
    got="$(ANTHROPIC_API_KEY=test-key-for-the-local-fake-server "$IRIS" run "$f" 2>/tmp/iris-err | tr -d '\r')"
    want="$(tr -d '\r' < "${f%.iris}.out")"
    if [ "$got" == "$want" ]; then ok; else bad "live/$name" "$(head -5 /tmp/iris-err)" "$(diff <(echo "$got") <(echo "$want") | head -6)"; fi
done

for f in "$HERE"/trap/*.iris; do
    name="$(basename "$f")"
    want="$(grep -m1 '^# expect-trap:' "$f" | sed 's/^# expect-trap:[ ]*//' | tr -d '\r')"
    err="$("$IRIS" run "$f" 2>&1 >/dev/null)"
    code=$?
    if [ $code -eq 2 ] && [[ "$err" == *"$want"* ]]; then ok; else bad "trap/$name" "exit code $code, wanted 2 with: $want" "$(echo "$err" | head -3)"; fi
done

for f in "$HERE"/errors/*.iris; do
    name="$(basename "$f")"
    spec="$(grep -m1 '^# expect:' "$f" | sed 's/^# expect://' | tr -d '\r')"
    [ -z "$spec" ] && continue
    want="$(echo "$spec" | tr ',' '\n' | tr -d ' ' | grep . | sort -u | tr '\n' ' ')"
    got="$("$IRIS" check "$f" --json 2>/dev/null | grep -o '"code": "[A-Z0-9]*"' | sed 's/.*: "//; s/"//' | sort -u | tr '\n' ' ')"
    if [ "$got" == "$want" ]; then ok; else bad "errors/$name" "got:      $got" "expected: $want"; fi
done

for f in "$HERE"/fix/*.iris; do
    name="$(basename "$f")"
    tmp="/tmp/iris-fix-$$-$name"
    tr -d '\r' < "$f" > "$tmp"
    if "$IRIS" fix "$tmp" >/dev/null 2>/tmp/iris-err && [ "$(cat "$tmp")" == "$(tr -d '\r' < "${f%.iris}.fixed")" ]; then ok; else bad "fix/$name" "$(head -3 /tmp/iris-err)"; fi
    rm -f "$tmp"
done

echo "$pass passed, $fail failed  ($("$IRIS" version) on $(uname -sm))"
[ $fail -eq 0 ]
