#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

verus --crate-type lib src/verified.rs
cargo test --locked

out=target/p
mkdir -p "$out"
p compile --pfiles verification/p/Reduction.p --projname Reduction --outdir "$out"
dll="$out/PChecker/net8.0/Reduction.dll"

check_model() {
    p check "$dll" --testcase "$1" --schedules "$2" --seed 42 \
        --fail-on-maxsteps --outdir "$out/$1"
}

check_model tcNormal 1000
check_model tcSplit 100

# Require a fresh failing trace for the specific hash-only counterexample.
out=$(mktemp -d "$out/negative.XXXXXX")
if check_model tcCollision 1; then
    echo 'Expected the hash-only model to lose a station' >&2
    exit 1
else
    status=$?
    test "$status" -eq 1
    grep -F 'station map differs from sequential reference' \
        "$out/tcCollision/BugFinding/Reduction_0_0.txt"
    echo "Expected collision reproduced. Trace in $out/tcCollision/BugFinding"
fi
