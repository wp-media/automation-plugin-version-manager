#!/bin/bash
#
# pin-watch.sh — runs `apvm-qa.sh check-pins` and keeps one GitHub issue in step with it
# (CI: .github/workflows/qa-pins.yml). A mismatch opens the issue, or updates its body
# (with a comment when the report changed); a clean run comments on it and closes it;
# download failures and errors touch no issue. Never re-pins: a human verifies first.
#
# Usage: pin-watch.sh [LOCK DOCKERFILE]   (passed to check-pins)
# Needs: gh, authenticated by GH_TOKEN; GH_REPO names the repository.
# Exit: check-pins' status (0 all match, 2 mismatch, 3 only downloads failed, 1 error).
set -euo pipefail

readonly TITLE='QA mirror: a pinned download no longer matches upstream'
HERE=$(dirname -- "${BASH_SOURCE[0]}")
readonly HERE

# run_url — the URL of this workflow run, or `a local run` outside Actions.
run_url() {
	if [[ -n ${GITHUB_RUN_ID:-} ]]; then
		printf '%s/%s/actions/runs/%s\n' "${GITHUB_SERVER_URL:-https://github.com}" "${GITHUB_REPOSITORY:-}" "$GITHUB_RUN_ID"
	else
		echo 'a local run'
	fi
}

# issue_body REPORT — the issue text: the report and how to verify before re-pinning.
issue_body() {
	cat <<EOF
The scheduled pin check found a pinned download of the QA mirror whose digest no longer matches its pin, so the next \`E2E QA mirror\` CI build will fail until it is re-pinned. Last seen in $(run_url).

\`\`\`text
$1
\`\`\`

**Do not re-pin blindly.** Upstream may have re-packed the same release, or the content may have changed.

1. Download the URL and confirm its digest equals \`actual\` above.
2. For a wordpress.org plugin zip, compare its files with the SVN tag (\`svn export https://plugins.svn.wordpress.org/<slug>/tags/<version>\`; \`svn log -v\` on the tag shows what changed and when). The plugin header must still state the pinned version. For WordPress core or WP-CLI, compare with the release's published checksums.
3. Only when the content is what the pin intended, update the pin (\`tests/e2e/sites/qa/plugins.lock\`, or the WP-CLI \`ARG\`s of \`tests/e2e/sites/qa/Dockerfile\` and \`tests/e2e/sites/target/Dockerfile\`) and say what you verified in the commit message. Example: commit "fix(e2e): re-pin mainwp-child 6.5 after wordpress.org re-packed its zip".

This issue is closed automatically when every pin matches again.
EOF
}

# open_issue — prints the number of the open issue titled TITLE, or nothing.
open_issue() {
	gh issue list --state open --search "in:title \"$TITLE\"" --json number,title \
		--jq "map(select(.title == \"$TITLE\")) | .[0].number // empty"
}

# report_mismatch REPORT — opens the issue, or refreshes the open one's body; comments
# only when the report changed, so a daily run does not repeat itself.
report_mismatch() {
	local number body old
	number=$(open_issue)
	body=$(issue_body "$1")
	if [[ -z $number ]]; then
		gh issue create --title "$TITLE" --body "$body"
		return
	fi
	old=$(gh issue view "$number" --json body --jq .body)
	gh issue edit "$number" --body "$body" >/dev/null
	if [[ $old != *"$1"* ]]; then
		gh issue comment "$number" --body "The mismatch report changed; the body now holds the latest one ($(run_url))."
	fi
	echo "pin-watch: updated issue #$number"
}

# report_clean — closes the open issue, if any, with a comment.
report_clean() {
	local number
	number=$(open_issue)
	[[ -n $number ]] || return 0
	gh issue close "$number" --comment "Every pin matches upstream again ($(run_url)). Closing."
}

main() {
	local report rc=0
	report=$(bash "$HERE/apvm-qa.sh" check-pins "$@") || rc=$?
	printf '%s\n' "$report"
	case $rc in
	0) report_clean ;;
	2)
		echo "::error::a pinned download no longer matches upstream (see the issue)"
		report_mismatch "$report"
		;;
	3) echo "::error::pinned downloads failed (network or upstream); no pin was compared for them, no issue opened" ;;
	*) echo "::error::check-pins failed with exit $rc" ;;
	esac
	return "$rc"
}

main "$@"
