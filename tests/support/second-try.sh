#!/usr/bin/env bash
#
# second-try.sh — prints which jobs of a workflow get a second try, as `jobs=JSON` for
# $GITHUB_OUTPUT: those that did not say that they succeeded, with `{}` for none. Each is
# also told as a warning, on stderr. For .github/workflows/container-pins.yml.
#
# Environment:
#   ALL   Every job with the entries of its matrix: {"disk": ["docker", "podman"]}.
#   DONE  The outputs of the first try: {"disk-docker": "true"}. Anything but "true", or
#         no output, is no success: a runner that was lost says nothing.
set -euo pipefail

left=$(jq -cn --argjson all "${ALL:?is the list of jobs}" --argjson succeeded "${DONE:?is what succeeded}" '
	$all
	| with_entries(.key as $job | .value |= map(select($succeeded["\($job)-\(.)"] != "true")))
	| with_entries(select(.value != []))')
jq -r 'to_entries[] | "\(.key) (\(.value[]))"' <<<"$left" |
	while read -r job; do
		echo "::warning title=Second try::$job did not succeed the first time: its log under \"First try\" tells why" >&2
	done
echo "jobs=$left"
