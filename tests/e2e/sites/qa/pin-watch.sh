#!/bin/bash
#
# pin-watch.sh — runs `apvm-qa.sh check-pins` and tells its result as GitHub shows it (CI:
# .github/workflows/qa-pins.yml): an error at the top of the run, and the report in the
# run's summary. Never re-pins: a human verifies first (README.md, "Pins").
#
# Usage: pin-watch.sh [LOCK DOCKERFILE]   (passed to check-pins)
# Environment: GITHUB_STEP_SUMMARY, the file of the summary; without it there is none.
# Exit: check-pins' status (0 all match, 2 mismatch, 3 only downloads failed, 1 error).
set -euo pipefail

HERE=$(dirname -- "${BASH_SOURCE[0]}")
readonly HERE

# mismatched REPORT — prints the names of the pins that differ, as `a, b`.
mismatched() {
	awk '/^MISMATCH /{printf "%s%s", sep, $2; sep = ", "}' <<<"$1"
}

# summarize REPORT — adds the report to the run's summary.
summarize() {
	[[ -n ${GITHUB_STEP_SUMMARY:-} ]] || return 0
	# shellcheck disable=SC2016 # the backticks are Markdown's
	printf '### Pins of the QA mirror\n\n```text\n%s\n```\n' "$1" >>"$GITHUB_STEP_SUMMARY"
}

main() {
	local report rc=0
	report=$(bash "$HERE/apvm-qa.sh" check-pins "$@") || rc=$?
	printf '%s\n' "$report"
	summarize "$report"
	case $rc in
	0) ;;
	2) echo "::error title=A pinned download no longer matches upstream::$(mismatched "$report"): the next E2E QA mirror build fails. Do not re-pin blindly: verify first, see tests/e2e/sites/qa/README.md, Re-pin" ;;
	3) echo "::error title=Pinned downloads failed::network or upstream; no pin was compared for them. If it stays, look at the URLs in the log" ;;
	*) echo "::error title=The pins could not be checked::check-pins failed with exit $rc, see the log" ;;
	esac
	return "$rc"
}

main "$@"
