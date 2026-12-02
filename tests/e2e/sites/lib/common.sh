# shellcheck shell=bash
# The settings below are read by the scripts that source this file.
# shellcheck disable=SC2034
#
# Shared helpers for harness.sh and verify.sh. Source it; do not run it.
# Compatible with bash 3.2 (macOS /bin/bash): no associative arrays, no mapfile.

E2E_DIR=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." >/dev/null && pwd)
STATE_DIR="$E2E_DIR/.state"
KEY_FILE="$STATE_DIR/id_ed25519"
KNOWN_HOSTS="$STATE_DIR/known_hosts"
SSH_CONFIG="$STATE_DIR/ssh_config"
ENV_FILE="$STATE_DIR/env"
LOCK_DIR="$STATE_DIR/verify.lock"
RESULTS_DIR=${APVM_E2E_RESULTS_DIR:-$STATE_DIR/results}
SSH_PORT=${APVM_E2E_SSH_PORT:-2722}
HTTP_PORT=${APVM_E2E_HTTP_PORT:-8722}
SSH_HOST=127.0.0.1
# The QA mirror (`up --qa`): its host keys in a file of their own (the target's file must
# hold only the target's keys, see README.md), ports at base + 1000 by default (so a
# checkout that moves its base ports moves its mirror too), one site-path variable.
QA_KNOWN_HOSTS="$STATE_DIR/known_hosts_qa"
QA_LOCAL_PLUGINS="$STATE_DIR/qa.plugins.local"
QA_SITE_PATH=${APVM_E2E_QA_SITE_PATH:-/var/www/html/qa-site}
QA_ALIAS=apvm-qa
QA_LOGIN_USER=ubuntu

# One compose project (containers, network, image) per checkout, so worktrees never
# recreate or remove each other's harness.
PROJECT="apvm-e2e-$(printf '%s' "$E2E_DIR" | cksum | cut -d ' ' -f 1)"

# Every user that can log in with the harness key (see README.md).
LOGIN_USERS="root deploy plain pwsudo mixed ttyreq fishy noisy dashy zshy tcshy ftpuser"

# die MESSAGE... — prints an error and exits 1.
die() {
	echo "error: $*" >&2
	exit 1
}

# is_port VALUE — true when VALUE is a decimal port number in 1-65535 (no sign, no
# leading 0: bash arithmetic reads `0…` as octal). Checked before any arithmetic, which
# would evaluate an expression held in a variable, `$(…)` included.
is_port() {
	case $1 in
	'' | 0* | *[!0-9]* | ??????*) return 1 ;;
	esac
	[ "$1" -le 65535 ]
}

# check_port NAME VALUE [HINT] — exits unless VALUE is a port number (is_port).
check_port() {
	is_port "$2" || die "$1 must be a port number in 1-65535 (got '$2')${3:+; $3}"
}

check_port APVM_E2E_SSH_PORT "$SSH_PORT"
check_port APVM_E2E_HTTP_PORT "$HTTP_PORT"
QA_SSH_PORT=${APVM_E2E_QA_SSH_PORT:-$((SSH_PORT + 1000))}
QA_HTTP_PORT=${APVM_E2E_QA_HTTP_PORT:-$((HTTP_PORT + 1000))}
check_port APVM_E2E_QA_SSH_PORT "$QA_SSH_PORT" "it defaults to APVM_E2E_SSH_PORT + 1000"
check_port APVM_E2E_QA_HTTP_PORT "$QA_HTTP_PORT" "it defaults to APVM_E2E_HTTP_PORT + 1000"

# compose ARG... — runs docker compose on this checkout's project, with the QA mirror's
# ports and site path. compose.yaml requires APVM_E2E_AUTHORIZED_KEY for every command;
# `up` sets the real key (see harness.sh), other commands never recreate a container, so
# a placeholder satisfies them.
compose() {
	APVM_E2E_AUTHORIZED_KEY=${APVM_E2E_AUTHORIZED_KEY:-unused} \
		APVM_E2E_QA_SSH_PORT=$QA_SSH_PORT APVM_E2E_QA_HTTP_PORT=$QA_HTTP_PORT \
		APVM_E2E_QA_SITE_PATH=$QA_SITE_PATH \
		docker compose --project-name "$PROJECT" --project-directory "$E2E_DIR" \
		-f "$E2E_DIR/compose.yaml" "$@"
}

# target_exec ARG... — runs a command as root in the target container, without a TTY.
target_exec() {
	compose exec -T target "$@"
}

# qa_exec ARG... — runs a command as root in the QA mirror container, without a TTY.
qa_exec() {
	compose --profile qa exec -T qa "$@"
}

# service_running NAME — true when compose service NAME (`target`, `qa`, …) is running.
service_running() {
	compose --profile qa ps --status running --services | grep -qxF "$1"
}

# published_port SERVICE PORT — prints the host port the running SERVICE publishes for
# its container PORT (`compose port` prints `127.0.0.1:<port>`); fails unless it is one.
published_port() {
	local out
	out=$(compose --profile qa port "$1" "$2") || return 1
	out=${out##*:}
	is_port "$out" || return 1
	printf '%s' "$out"
}

# check_state_path — refuses checkout paths ssh_config cannot express: OpenSSH expands
# `%` tokens in IdentityFile/UserKnownHostsFile, and a `"` or newline breaks the quoting.
check_state_path() {
	case $STATE_DIR in
	*%* | *\"* | *$'\n'*) die "the checkout path contains %, \" or a newline, which ssh_config cannot express: $STATE_DIR" ;;
	esac
}

# verify_running — true while a live verify.sh holds the run lock (prints its PID).
verify_running() {
	local pid
	pid=$(cat "$LOCK_DIR/pid" 2>/dev/null) || return 1
	[ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && printf '%s' "$pid"
}

# known_hosts_name [PORT] — prints the host as OpenSSH looks it up in known_hosts:
# `[host]:port`, or the bare host on port 22. PORT defaults to the target's.
known_hosts_name() {
	local port=${1:-$SSH_PORT}
	if [ "$port" = 22 ]; then printf '%s' "$SSH_HOST"; else printf '[%s]:%s' "$SSH_HOST" "$port"; fi
}

# q VALUE — prints VALUE as one POSIX single-quoted shell word (' → '\'').
q() {
	local quote="'" escaped="'\\''"
	printf "'%s'" "${1//$quote/$escaped}"
}

# new_nonce — prints a random framing marker, like the plan's per-call nonce (§6.1).
new_nonce() {
	printf 'apvm-%s' "$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"
}

# after_nonce NONCE TEXT — prints the lines of TEXT after the first line equal to NONCE.
after_nonce() {
	printf '%s\n' "$2" | awk -v nonce="$1" 'seen { print } $0 == nonce { seen = 1 }'
}

# ssh_to USER ARG... — ssh to the target as USER through the generated ssh_config.
ssh_to() {
	local user=$1
	shift
	ssh -F "$SSH_CONFIG" "apvm-e2e-$user" "$@"
}
