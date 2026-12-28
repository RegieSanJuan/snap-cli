# Only invoked on a dedicated, single-use host by the manual G0 workflow.
set -euo pipefail
: "${BROWSER:?}" "${PINNED_SHA256:?}" "${GITHUB_STEP_SUMMARY:?}"
[[ ${SNAP_BENCH_DISPOSABLE_RUNNER:-} == 1 ]]
out=target/g0
failed=0

check() {
    local label=$1 log=$2
    shift 2
    if "$@" > "$out/$log" 2>&1; then
        echo "- $label passed" >> "$out/decision.md"
    else
        echo "- $label failed. See $log" >> "$out/decision.md"
        failed=1
    fi
}

echo "## G0 on $(uname -sm) at $(git rev-parse HEAD)" > "$out/decision.md"
for run in first second; do
    check "$run measurement" "$run.log" cargo xtask bench --profile g0 --disposable-runner \
        --browser "$BROWSER" --browser-sha256 "$PINNED_SHA256" --seed 19 --out "$out/$run"
    check "$run eligibility" "$run-gate.md" cargo xtask bench-report "$out/$run" --gate
done

if [[ $(uname -s) == Linux && $failed == 0 ]]; then
    for run in first second; do
        check "$run Linux gap" "$run-gap.md" node benchmarks/g0-gap.mjs "$out/$run-gate.md"
        cat "$out/$run-gap.md" >> "$out/decision.md"
    done
fi
check 'Repeatability (10%)' comparison.md cargo xtask bench-compare "$out/first" "$out/second"
cat "$out/decision.md" >> "$GITHUB_STEP_SUMMARY"
exit "$failed"
