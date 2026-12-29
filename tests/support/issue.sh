# shellcheck shell=bash
#
# issue.sh — keeps one GitHub issue in step with a check that runs on a schedule. Sourced
# by such a check, which exports ISSUE_TITLE before it calls anything here. The exact
# title is the key, among the issues that GitHub Actions itself opened: anyone may open
# one with that title. There is one such open issue at most.
#
# Needs: gh, authenticated by GH_TOKEN; GH_REPO names the repository. Every gh call is
# checked: a failed lookup must never lead to a second issue.

# run_url — the URL of this workflow run, or `a local run` outside Actions.
run_url() {
	if [[ -n ${GITHUB_RUN_ID:-} ]]; then
		printf '%s/%s/actions/runs/%s\n' "${GITHUB_SERVER_URL:-https://github.com}" "${GITHUB_REPOSITORY:-}" "$GITHUB_RUN_ID"
	else
		echo 'a local run'
	fi
}

# may_use_gh — fails without GH_TOKEN and GH_REPO. gh would then take the login and the
# repository of whoever runs this, and change issues in their name.
may_use_gh() {
	[[ -n ${GH_TOKEN:-} && -n ${GH_REPO:-} ]] && return 0
	echo "::error::no issue is touched without GH_TOKEN and GH_REPO" >&2
	return 1
}

# open_issue — prints the number of the open issue titled ISSUE_TITLE that the workflows'
# own token opened, or nothing. Lists open issues directly: the search index lags, which
# could open a duplicate. Every use of gh here starts with this.
open_issue() {
	may_use_gh || return 1
	# ISSUE_TITLE as env.ISSUE_TITLE: gh's --jq has no --arg. An app's login is `app/…`
	# (gh's api/queries_issue.go, Author.MarshalJSON), which no person's can be
	gh issue list --state open --limit 500 --json number,title,author \
		--jq 'map(select(.title == env.ISSUE_TITLE and .author.login == "app/github-actions")) | .[0].number // empty'
}

# put_issue BODY ESSENCE COMMENT — opens the issue, or refreshes the open one's body;
# comments only when what the function ESSENCE prints for a body changed, so that a
# regular run does not repeat itself.
put_issue() {
	local number old
	number=$(open_issue) || return 1
	if [[ -z $number ]]; then
		gh issue create --title "$ISSUE_TITLE" --body "$1" || return 1
		return 0
	fi
	old=$(gh issue view "$number" --json body --jq .body) || return 1
	gh issue edit "$number" --body "$1" >/dev/null || return 1
	if [[ $("$2" "$old") != "$("$2" "$1")" ]]; then
		gh issue comment "$number" --body "$3" || return 1
	fi
	echo "updated issue #$number"
}

# close_issue COMMENT — closes the open issue, if any, with a comment.
close_issue() {
	local number
	number=$(open_issue) || return 1
	[[ -n $number ]] || return 0
	gh issue close "$number" --comment "$1" || return 1
}

# sync_failed — prints the error line for a failed gh call.
sync_failed() {
	echo "::error::issue sync failed (a gh call failed; see above)"
}
