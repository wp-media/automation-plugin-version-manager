#!/bin/sh
#
# QA mirror entrypoint. /run is a fresh tmpfs on every container start (compose.yaml), so
# no stale pid, socket or ready mark survives a restart. Order: runtime dirs, MySQL
# (bounded wait), provisioning (apvm-qa start), PHP-FPM with QA's effective umask, nginx,
# the ready mark, then sshd. This shell stays the main process: on SIGTERM/SIGINT (docker
# stop) it shuts every service down, MySQL cleanly, before Docker's grace period would
# SIGKILL it; if sshd exits on its own, the container stops the same way.
set -eu

readonly MYSQL_LOG=/var/log/mysql/error.log
readonly MYSQL_WAIT_SECS=60

# wait_for_mysql — waits up to MYSQL_WAIT_SECS for the local socket to answer; on timeout
# prints the server log's tail and exits 1.
wait_for_mysql() {
	waited=0
	until mysqladmin --connect-timeout=2 ping >/dev/null 2>&1; do
		if [ "$waited" -ge "$MYSQL_WAIT_SECS" ]; then
			echo "apvm-qa: MySQL did not answer within ${MYSQL_WAIT_SECS} s; log tail:" >&2
			tail -n 40 "$MYSQL_LOG" >&2 || true
			exit 1
		fi
		sleep 1
		waited=$((waited + 1))
	done
}

mysqld_pid=

# shutdown_services — stops sshd, nginx and PHP-FPM, then MySQL cleanly (`mysqladmin
# shutdown`, else SIGTERM, which mysqld also handles as a normal shutdown; no crash
# recovery at the next start), and waits for its children. A service that never started
# is skipped. A signal during `apvm-qa start` is handled once it returns (sh defers traps
# while a foreground command runs); the first start is idempotent either way.
shutdown_services() {
	for pidfile in /run/sshd.pid /run/nginx.pid /run/php/php8.5-fpm.pid; do
		if [ -s "$pidfile" ]; then kill -TERM "$(cat "$pidfile")" 2>/dev/null || true; fi
	done
	if [ -n "$mysqld_pid" ] && ! mysqladmin --connect-timeout=2 shutdown >/dev/null 2>&1; then
		kill -TERM "$mysqld_pid" 2>/dev/null || true
	fi
	wait
}

# on_signal — the TERM/INT handler: shuts down and exits 0 (a requested stop). Further
# TERM/INT are ignored, not reset: under `init: true` this shell is not PID 1, so a
# default disposition would let a second signal kill it before MySQL finished.
# shellcheck disable=SC2317,SC2329 # invoked by the trap below
on_signal() {
	trap '' TERM INT
	echo "apvm-qa: stopping"
	shutdown_services
	exit 0
}

trap on_signal TERM INT

install -d -m 0755 -o mysql -g mysql /run/mysqld
install -d -m 0755 -o www-data -g www-data /run/php
install -d -m 0755 /run/sshd /run/apvm-qa

# The package's postinst initializes the data dir at build; this covers an image without.
if [ ! -d /var/lib/mysql/mysql ]; then
	mysqld --initialize-insecure --user=mysql
fi
mysqld --user=mysql &
mysqld_pid=$!
wait_for_mysql

apvm-qa start

# PHP-FPM's effective umask on QA (PHP-created files 0644, dirs 0755).
(umask 022 && php-fpm8.5 --pid /run/php/php8.5-fpm.pid)
nginx
/usr/sbin/sshd -D -e &
sshd_pid=$!
touch /run/apvm-qa/ready
echo "apvm-qa: ready"
# Returns when sshd exits, or early when a trapped signal arrives (on_signal then runs).
status=0
wait "$sshd_pid" || status=$?
trap '' TERM INT # a stop during this shutdown must not cut MySQL's short (see on_signal)
echo "apvm-qa: sshd exited ($status); stopping" >&2
shutdown_services
exit 1
