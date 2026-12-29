#!/usr/bin/env bash
#
# second-try.sh — which jobs of a workflow did not succeed: what gets a second try, and
# whether the run failed. For .github/workflows/container-pins.yml.
#
# Usage: second-try.sh COMMAND
#   left    Print them as `jobs=JSON` for $GITHUB_OUTPUT, `{}` for none, and a warning for
#           each on stderr.
#   result  Fail, with an error for each, unless there are none.
#
# Environment:
#   ALL   The jobs that ran, with the entries of their matrix: {"disk": ["docker", "podman"]}.
#         Empty is an error: whoever made the list did not succeed.
#   DONE  What they said: {"disk-docker": "true"}. Anything but "true", or no output, is no
#         success: a runner that was lost says nothing.
set -euo pipefail

# left — prints the jobs without a success, in the form of ALL.
left() {
	jq -cn --argjson all "${ALL:?is the list of jobs}" --argjson succeeded "${DONE:?is what succeeded}" '
		$all
		| with_entries(.key as $job | .value |= map(select($succeeded["\($job)-\(.)"] != "true")))
		| with_entries(select(.value != []))'
}

# tell LEVEL TITLE TEXT JOBS — prints an annotation of GitHub's for each of the jobs.
tell() {
	jq -r --arg start "::$1 title=$2::" --arg text "$3" \
		'to_entries[] | "\($start)\(.key) (\(.value[])) \($text)"' <<<"$4" >&2
}

jobs=$(left)
case "${1:-}" in
left)
	tell warning "Second try" 'did not succeed the first time: its log under "First try" tells why' "$jobs"
	echo "jobs=$jobs"
	;;
result)
	tell error "Failed twice" 'did not succeed: its log under "Second try" tells why' "$jobs"
	[ "$jobs" = '{}' ]
	;;
*)
	echo "usage: second-try.sh left | result" >&2
	exit 2
	;;
esac
