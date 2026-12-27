# shellcheck shell=bash
#
# Group `qa` — the QA mirror (`harness.sh up --qa`) against its committed baseline (plan
# §3.7, P13.3). Run only by `verify.sh --qa`, which reads the mirror's settings from
# .state/env (QA_SITE_PATH, QA_KNOWN_HOSTS) and resets the mirror before and after.
# `qa.facts` compares only `contract.*` lines, so routine package, point-release and
# kernel updates never turn it red (`qa.info` records the rest).

QA_DIR="$E2E_DIR/qa"
# The site's files owner and group on the mirror, as on QA (§3.7).
QA_OWNER=www-data
# What the mirror's image installed (`kind slug version status`, P13.1).
QA_INSTALLED=/usr/local/share/apvm-qa/installed.lock
# The WordPress version the mirror runs: plugins.lock's `core` row.
QA_WP_VERSION=$(awk '$1 == "core" { print $3 }' "$QA_DIR/plugins.lock")
# The last capture of the mirror (set by qa_capture, read by qa.facts and qa.info).
QA_CAPTURE=""
# The mirror's site state (set by qa_site_state, read by qa.reset).
QA_STATE=""

# ---------------------------------------------------------------------------
# Pure helpers (stdin/arguments in, stdout out)
# ---------------------------------------------------------------------------

# lock_slugs — prints the sorted `KIND:SLUG` of a lock read on stdin (plugins.lock or
# installed.lock), comments, blank lines and the `core` row left out.
lock_slugs() {
	awk '!/^#/ && NF >= 2 && $1 != "core" { print $1 ":" $2 }' | LC_ALL=C sort -u
}

# trim TEXT — prints TEXT without leading and trailing whitespace.
trim() {
	local text=$1
	text=${text#"${text%%[![:space:]]*}"}
	printf '%s' "${text%"${text##*[![:space:]]}"}"
}

# active_ignores ABSENT — prints the key globs of facts.ignore (read on stdin) that apply,
# one per line: plain lines always, `if-absent:<slug> <glob>` lines only when <slug> is
# one of the space-separated plugin slugs ABSENT (in plugins.lock, not in the build).
active_ignores() {
	local line rule slug
	while IFS= read -r line || [ -n "$line" ]; do
		rule=$(trim "${line%%#*}")
		[ -n "$rule" ] || continue
		case $rule in
		if-absent:*)
			slug=${rule#if-absent:}
			slug=${slug%%[[:space:]]*}
			case " $1 " in *" $slug "*) ;; *) continue ;; esac
			rule=$(trim "${rule#if-absent:"$slug"}")
			;;
		esac
		printf '%s\n' "$rule"
	done
}

# drop_ignored GLOBS — prints the `class.key=value` lines of stdin whose key, without its
# `contract.` prefix, matches none of GLOBS (newline-separated shell patterns).
drop_ignored() {
	local line key glob keep
	while IFS= read -r line; do
		key=${line%%=*}
		key=${key#contract.}
		keep=1
		while IFS= read -r glob; do
			[ -n "$glob" ] || continue
			# shellcheck disable=SC2254 # the glob is a pattern on purpose
			case $key in $glob)
				keep=0
				break
				;;
			esac
		done <<<"$1"
		if [ "$keep" = 1 ]; then printf '%s\n' "$line"; fi
	done
}

# absent_plugins LOCK INSTALLED — prints the space-separated plugin slugs listed in LOCK
# (KIND:SLUG lines) but missing from INSTALLED (the same shape).
absent_plugins() {
	LC_ALL=C comm -23 <(printf '%s\n' "$1") <(printf '%s\n' "$2") |
		awk -F: '$1 == "plugin" { printf "%s%s", sep, $2; sep = " " }'
}

# apvm_path_ok PATH — true when apvm's path rule (`[A-Za-z0-9._/\:+-]`, the inventory's
# local paths) accepts PATH.
apvm_path_ok() {
	case $1 in
	'' | *[!A-Za-z0-9._/\\:+-]*) return 1 ;;
	esac
}

# probe_summary JSON — prints `ok|login|switch|owner:group|runs_as|wordpress` of the first
# site of `apvm site test --json`, or `unparsable: <error>`.
probe_summary() {
	python3 -c '
import json, sys
try:
    site = json.loads(sys.argv[1])["sites"][0]
    probe = site["probe"]
    ident = probe["identity"]
    print("|".join([json.dumps(site["ok"]), probe["login"]["user"]["name"], ident["switch"],
        ident["owner"]["name"] + ":" + ident["group"]["name"], ident["runs_as"],
        probe["wordpress"]["version"]]))
except Exception as e:
    print("unparsable: %r" % e)' "$1"
}

# json_array_length TEXT — prints the length of TEXT when it is a JSON array; fails
# otherwise.
json_array_length() {
	python3 -c '
import json, sys
try:
    value = json.loads(sys.argv[1])
except ValueError:
    sys.exit(1)
if not isinstance(value, list):
    sys.exit(1)
print(len(value))' "$1"
}

# ---------------------------------------------------------------------------
# Mirror access
# ---------------------------------------------------------------------------

# qa_as_owner SCRIPT — runs a shell SCRIPT on the mirror as the site's owner, through its
# login user's sudo (the plan's `run_as = auto`, §6.2); sets RUN_* like run_framed.
qa_as_owner() {
	run_framed "$QA_ALIAS" 'sh -s' "$(framed "sudo -n -u $QA_OWNER -g $QA_OWNER -- sh -c $(q "$1")")"
}

# qa_wp ARG... — prints the plan's hermetic WP-CLI command line (§6.1) for the mirror's
# site, every word quoted.
qa_wp() {
	local args="" arg
	for arg in "$@"; do args="$args $(q "$arg")"; done
	printf 'env WP_CLI_CONFIG_PATH=/dev/null wp --skip-packages --path=%s%s' "$(q "$QA_SITE_PATH")" "$args"
}

# qa_capture — runs capture.sh on the mirror (as on QA: over SSH, on stdin) with
# plugins.lock's slugs; QA_CAPTURE gets its stdout, and a copy goes to the results dir.
# Returns capture.sh's exit status (its stderr is noted).
qa_capture() {
	local slugs rc
	slugs=$(lock_slugs <"$QA_DIR/plugins.lock" | tr '\n' ' ')
	# shellcheck disable=SC2086 # one word per slug ([a-z0-9_-] by the lock's format)
	QA_CAPTURE=$(ssh -F "$SSH_CONFIG" "$QA_ALIAS" sh -s -- "$(q "$QA_SITE_PATH")" $slugs \
		<"$QA_DIR/capture.sh" 2>"$WORK_DIR/capture.err")
	rc=$?
	printf '%s\n' "$QA_CAPTURE" >"$RESULTS_DIR/qa-capture.txt"
	[ -s "$WORK_DIR/capture.err" ] && note_block "capture.sh stderr" "$(cat "$WORK_DIR/capture.err")"
	return "$rc"
}

# ---------------------------------------------------------------------------
# Checks
# ---------------------------------------------------------------------------

# check_qa_self_test — capture.sh's self-check fixtures pass, the staged local lock is
# git-ignored, and plugins.lock lists exactly capture.sh's fixed slug set.
check_qa_self_test() {
	local ok=0 out lock fixed
	if out=$(sh "$QA_DIR/tests/self-test.sh" 2>&1); then
		note "ok    tests/self-test.sh: $(tail -n 1 <<<"$out")"
	else
		note_block "FAIL  tests/self-test.sh" "$out"
		ok=1
	fi
	if git -C "$E2E_DIR" check-ignore -q qa/.local/plugins.lock; then
		note "ok    qa/.local/plugins.lock is git-ignored"
	else
		note "FAIL  qa/.local/plugins.lock is not git-ignored (it may hold local plugin rows)"
		ok=1
	fi
	lock=$(lock_slugs <"$QA_DIR/plugins.lock")
	fixed=$(sh "$QA_DIR/capture.sh" --slugs | LC_ALL=C sort -u)
	expect_eq "plugins.lock slugs = capture.sh --slugs" "$(paste -sd ' ' - <<<"$lock")" "$(paste -sd ' ' - <<<"$fixed")" || ok=1
	return $ok
}

# check_qa_facts — the mirror's `contract.*` facts equal facts.txt, minus the keys
# facts.ignore lets differ (its `if-absent:` lines only for plugins the image lacks).
check_qa_facts() {
	local installed absent globs expected actual delta
	qa_capture || {
		note "FAIL  capture.sh exited $?"
		return 1
	}
	installed=$(qa_exec cat "$QA_INSTALLED") || {
		note "FAIL  cannot read $QA_INSTALLED in the mirror"
		return 1
	}
	absent=$(absent_plugins "$(lock_slugs <"$QA_DIR/plugins.lock")" "$(lock_slugs <<<"$installed")")
	note "plugins left out of the build: ${absent:-none}"
	globs=$(active_ignores "$absent" <"$QA_DIR/facts.ignore")
	note_block "ignored keys (facts.ignore)" "$globs"
	expected=$(drop_ignored "$globs" <"$QA_DIR/facts.txt")
	actual=$(grep '^contract\.' <<<"$QA_CAPTURE" | drop_ignored "$globs")
	if delta=$(diff <(printf '%s\n' "$expected") <(printf '%s\n' "$actual")); then
		note "ok    $(wc -l <<<"$actual" | tr -d ' ') contract lines equal the baseline"
		return 0
	fi
	note_block "FAIL  contract lines differ (< facts.txt, > mirror)" "$delta"
	return 1
}

# check_qa_info — records the capture's `info.*` lines (versions, kernel, architecture,
# free space): never an expectation.
check_qa_info() {
	[ -n "$QA_CAPTURE" ] || {
		note "no capture (qa.facts failed before it)"
		return 3
	}
	note_block "info" "$(grep '^info\.' <<<"$QA_CAPTURE")"
	return 2
}

# qa_apvm ARG... — runs $APVM_BIN with its home, inventory and cache in the run's work
# dir, so the user's ~/.apvm and ~/.ssh are never read or written.
qa_apvm() {
	HOME="$WORK_DIR/apvm-home" APVM_INVENTORY="$WORK_DIR/apvm-home/inventory.json" \
		APVM_CACHE_DIR="$WORK_DIR/apvm-home/cache" APVM_LICENSES="$WORK_DIR/apvm-home/licenses.json" \
		NO_COLOR=1 "$APVM_BIN" "$@"
}

# qa_apvm_step LABEL ARG... — runs qa_apvm ARG..., noting LABEL and its output on failure.
qa_apvm_step() {
	local label=$1 out
	shift
	if out=$(qa_apvm "$@" 2>&1); then return 0; fi
	note_block "FAIL  $label" "$out"
	return 1
}

# check_qa_identity — apvm itself (APVM_BIN) reaches the mirror like a real server and
# finds what it finds on QA: login `ubuntu`, identity www-data:www-data through sudo,
# WordPress $QA_WP_VERSION, ready. Multiplexing off: no master outlives the run.
check_qa_identity() {
	local path out
	if [ -z "${APVM_BIN:-}" ] || [ ! -x "$APVM_BIN" ]; then
		note "FAIL  APVM_BIN must name the apvm binary (cargo build -p apvm; APVM_BIN=\$PWD/target/debug/apvm), got '${APVM_BIN:-}'"
		return 1
	fi
	for path in "$SSH_CONFIG" "$QA_KNOWN_HOSTS" "$KEY_FILE"; do
		apvm_path_ok "$path" && continue
		note "FAIL  apvm refuses this local path (only [A-Za-z0-9._/\\:+-]): $path; use a checkout path without other characters"
		return 1
	done
	mkdir -p "$WORK_DIR/apvm-home"
	qa_apvm_step "server add" server add qa --host "$QA_ALIAS" --ssh-config "$SSH_CONFIG" \
		--known-hosts "$QA_KNOWN_HOSTS" --key "$KEY_FILE" --no-multiplex --no-test || return 1
	qa_apvm_step "site add" site add qa --server qa --path "$QA_SITE_PATH" --no-test || return 1
	out=$(qa_apvm site test qa --json 2>"$WORK_DIR/apvm.err")
	note "site test: exit $?"
	[ -s "$WORK_DIR/apvm.err" ] && note_block "  stderr" "$(cat "$WORK_DIR/apvm.err")"
	[ "$VERBOSE" = 1 ] && note_block "  stdout" "$out"
	expect_eq "ok|login|switch|identity|runs as|WordPress" "$(probe_summary "$out")" \
		"true|$QA_LOGIN_USER|sudo|$QA_OWNER:$QA_OWNER|sudo -u $QA_OWNER -g $QA_OWNER|$QA_WP_VERSION"
}

# check_qa_wpcli_output — `wp plugin list` with plugins loaded (WP_DEBUG is on, as on QA):
# the JSON must be the last stdout line; whatever precedes it is recorded.
check_qa_wpcli_output() {
	local last count
	qa_as_owner "$(qa_wp plugin list --format=json --skip-update-check)"
	expect_ran "wp plugin list" || return 1
	note "exit $RUN_RC"
	last=$(tail -n 1 <<<"$RUN_OUT")
	if ! count=$(json_array_length "$last"); then
		note_run "wp plugin list"
		note "FAIL  the last stdout line is not a JSON array"
		return 1
	fi
	note "last line: a JSON array of $count plugins"
	note_block "stdout before it" "$(sed '$d' <<<"$RUN_OUT")"
	note_block "stderr" "$RUN_ERR"
	return 2
}

# qa_site_state — sets QA_STATE to index.php's SHA-256 and the mirror's `blogname`
# option, on one line (not a command substitution: its notes would be lost).
qa_site_state() {
	qa_as_owner "cd $(q "$QA_SITE_PATH") && sha256sum index.php | cut -c 1-64 && $(qa_wp option get blogname --skip-plugins --skip-themes)" || {
		note_run "read index.php and blogname"
		return 1
	}
	QA_STATE=$(paste -sd ' ' - <<<"$RUN_OUT")
}

# check_qa_reset — a changed file and option come back after `apvm-qa reset`.
check_qa_reset() {
	local before
	qa_site_state || return 1
	before=$QA_STATE
	qa_as_owner "cd $(q "$QA_SITE_PATH") && echo '// apvm-qa reset probe' >>index.php && $(qa_wp option update blogname apvm-qa-reset-probe --skip-plugins --skip-themes)" || {
		note_run "change index.php and blogname"
		return 1
	}
	qa_site_state || return 1
	[ "$QA_STATE" != "$before" ] || {
		note "FAIL  the change did not take: $QA_STATE"
		return 1
	}
	note "changed: $QA_STATE"
	reset_qa
	qa_site_state || return 1
	expect_eq "index.php sha256, blogname after reset" "$QA_STATE" "$before"
}

group_qa() {
	check qa.self-test "Capture self-check, ignored local lock, lock slugs = capture set" check_qa_self_test
	check qa.facts "The mirror's contract facts equal facts.txt (minus facts.ignore)" check_qa_facts
	check qa.info "The mirror's info facts (recorded only)" check_qa_info
	check qa.identity "apvm site test: ubuntu, www-data:www-data via sudo, $QA_WP_VERSION, ready" check_qa_identity
	check qa.wpcli-output "wp plugin list with plugins loaded: JSON is the last line" check_qa_wpcli_output
	check qa.reset "apvm-qa reset restores a changed file and option" check_qa_reset
}
