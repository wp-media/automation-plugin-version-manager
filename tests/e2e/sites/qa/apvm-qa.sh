#!/bin/bash
#
# apvm-qa — provisions, checks and resets the APVM QA mirror (plan §3.7, P13.1).
# Installed in the image as /usr/local/bin/apvm-qa. Layout: ../README.md.
#
# Usage:
#   apvm-qa image   Build time: login user groups, WordPress, plugins and themes from the
#                   locks (every download happens here), the nginx vhost.
#   apvm-qa start   Container start: SSH key and host keys; the first time also the
#                   database, wp-config.php, the install, statuses, modes and the snapshot.
#   apvm-qa reset   Restore the site's files and database to the snapshot, and the shared
#                   state checks may touch (/tmp apvm leftovers, WP-CLI user configs, sudo
#                   timestamps).
#   apvm-qa health  Exit 0 once started, sshd, nginx and php-fpm8.5 run and the site
#                   answers 200.
#   apvm-qa wp-cli  Build time: installs WP-CLI $WP_CLI_VERSION, checked against
#                   $WP_CLI_SHA512 (the Dockerfile's ARGs).
#   apvm-qa check-pins [LOCK DOCKERFILE]
#                   Downloads every pinned zip of LOCK and the Dockerfile's WP-CLI and
#                   compares them with their pins; writes nothing. Defaults: plugins.lock
#                   and Dockerfile next to this script. Run on a host (CI: qa-pins.yml).
#                   Exit 0 all match, 2 a mismatch, 3 only downloads failed, 1 error
#                   (bad input, a failing hash tool).
set -euo pipefail

readonly STATE_DIR=/var/lib/apvm-qa
readonly RUN_DIR=/run/apvm-qa
readonly SHARE_DIR=/usr/local/share/apvm-qa
# The committed lock, then the optional local one (same format, may be empty).
readonly LOCKS=("$SHARE_DIR/plugins.lock" "$SHARE_DIR/plugins.local.lock")
# What `image` installed (kind slug version status), for later stages and checks.
readonly INSTALLED="$SHARE_DIR/installed.lock"
readonly SNAPSHOT_DIR="$STATE_DIR/snapshot"
readonly PROVISIONED="$STATE_DIR/provisioned"
readonly LOGIN_USER=ubuntu LOGIN_UID=1000
readonly OWNER=www-data
# Container-local credentials: the password is random and lands only in wp-config.php.
readonly DB_NAME=apvm_qa DB_USER=apvm_qa
readonly PERMALINKS='/%year%/%monthnum%/%day%/%postname%/'
# WordPress Beta Tester on the RC stream of the development channel, as on QA.
readonly BETA_TESTER_OPTION='{"channel":"development","stream-option":"rc"}'
SITE_PATH=${APVM_E2E_QA_SITE_PATH:-}

# die MESSAGE... — prints an error and exits 1.
die() {
	echo "apvm-qa: $*" >&2
	exit 1
}

# log MESSAGE... — prints a progress line.
log() {
	echo "apvm-qa: $*"
}

# check_site_path — the site root must sit below /var/www/html, in [A-Za-z0-9._+-]
# components none of which starts with `.` (it reaches nginx, sed, rsync and rm).
check_site_path() {
	[[ $SITE_PATH =~ ^/var/www/html(/[A-Za-z0-9_+-][A-Za-z0-9._+-]*)+$ ]] ||
		die "APVM_E2E_QA_SITE_PATH must be a path below /var/www/html in [A-Za-z0-9._+-] (got '$SITE_PATH')"
}

# random_secret — prints 48 random hex characters.
random_secret() {
	od -An -N24 -tx1 /dev/urandom | tr -d ' \n'
}

# ---------------------------------------------------------------------------
# locks
# ---------------------------------------------------------------------------

# lock_rows_of LOCK — prints LOCK's rows, comments and blank lines dropped.
lock_rows_of() {
	[[ -f $1 ]] || die "missing lock $1"
	sed -e 's/#.*//' -e '/^[[:space:]]*$/d' "$1"
}

# lock_rows — prints every row of both locks.
lock_rows() {
	local lock
	for lock in "${LOCKS[@]}"; do lock_rows_of "$lock"; done
}

# parse_row ROW — sets KIND SLUG VERSION STATUS SOURCE CHECKSUM from a lock row; exits on
# a malformed one.
parse_row() {
	local extra
	read -r KIND SLUG VERSION STATUS SOURCE CHECKSUM extra <<<"$1"
	[[ -z $extra && -n $CHECKSUM ]] || die "lock row needs 6 columns: $1"
	[[ $SLUG =~ ^[a-z0-9][a-z0-9_-]*$ ]] || die "bad slug in lock row: $1"
	[[ $VERSION =~ ^[0-9][0-9A-Za-z.+~-]*$ ]] || die "bad version in lock row: $1"
	case $KIND:$STATUS in
	core:- | plugin:active | plugin:inactive | theme:active | theme:inactive) ;;
	*) die "bad kind or status in lock row: $1" ;;
	esac
}

# ---------------------------------------------------------------------------
# pinned downloads
# ---------------------------------------------------------------------------

# curl limits. --max-time bounds one try and restarts on each retry; --retry-max-time
# stops starting retries after that many seconds, so one URL takes at most about
# retry-max-time + max-time. The build is generous (a slow mirror only slows the build);
# check-pins is tight, so a stall ends as a clean "download failed" well inside
# the `timeout-minutes` of its step in qa-pins.yml (self-test.sh checks the sum).
readonly BUILD_CURL_LIMITS=(--retry 5 --retry-max-time 600 --connect-timeout 30 --max-time 600)
readonly CHECK_CURL_LIMITS=(--retry 3 --retry-max-time 30 --connect-timeout 15 --max-time 60)

# download URL DEST LIMIT… — fetches URL to DEST with retries and the curl LIMIT flags;
# returns curl's status (non-zero: the download failed, nothing was compared).
download() {
	local url=$1 dest=$2
	shift 2
	curl -fsSL --retry-all-errors "$@" -o "$dest" "$url"
}

# got_data FILE — true when the download left a non-empty FILE. curl can exit 0 without
# one (8.18 stops at --retry-max-time on a Retry-After reply); a pinned file is never
# empty, so either way it is a failed download, not a digest to compare.
got_data() {
	[[ -s $1 ]]
}

# pin_ok PIN — true when PIN is `sha256:<64 hex>` or `sha512:<128 hex>`.
pin_ok() {
	[[ $1 =~ ^sha256:[0-9a-f]{64}$ || $1 =~ ^sha512:[0-9a-f]{128}$ ]]
}

# digest_of PIN FILE — prints FILE's digest with PIN's algorithm (`<algo>:<hex>`). Returns
# 1, printing nothing, for another algorithm than sha256/sha512, or when the hash tool
# fails or prints no digest of the algorithm's length.
digest_of() {
	local algo=${1%%:*} hex len
	case $algo in
	sha256) len=64 ;;
	sha512) len=128 ;;
	*) return 1 ;;
	esac
	# pipefail (set above) carries the tool's failure through `cut`.
	hex=$("${algo}sum" <"$2" | cut -d' ' -f1) || return 1
	[[ $hex =~ ^[0-9a-f]+$ && ${#hex} == "$len" ]] || return 1
	printf '%s:%s\n' "$algo" "$hex"
}

# pin_lines PIN ACTUAL — prints the expected and actual digests of a mismatch.
pin_lines() {
	printf '  expected: %s\n  actual:   %s\n' "$1" "$2"
}

# fetch_pinned URL PIN DEST — downloads URL and moves it to DEST only when its digest
# equals PIN; otherwise exits 1 naming the URL and both digests (DEST is never written).
fetch_pinned() {
	local part="$3.part" actual
	pin_ok "$2" || die "bad pin '$2' for $1"
	if ! download "$1" "$part" "${BUILD_CURL_LIMITS[@]}" || ! got_data "$part"; then
		rm -f -- "$part"
		die "download failed: $1"
	fi
	actual=$(digest_of "$2" "$part") || {
		rm -f -- "$part"
		die "cannot hash $1 (${2%%:*}sum failed)"
	}
	if [[ $actual != "$2" ]]; then
		rm -f -- "$part"
		{ echo "pin mismatch for $1" && pin_lines "$2" "$actual"; } | sed 's/^/apvm-qa: /' >&2
		exit 1
	fi
	mv -- "$part" "$3"
}

# fetch_zip URL CHECKSUM DEST — fetch_pinned for a lock zip, whose pin must be sha256.
fetch_zip() {
	[[ $2 =~ ^sha256: ]] || die "a zip needs a sha256: checksum ($1)"
	fetch_pinned "$@"
}

# wp_cli_url VERSION — the WP-CLI release phar's URL.
wp_cli_url() {
	printf 'https://github.com/wp-cli/wp-cli/releases/download/v%s/wp-cli-%s.phar\n' "$1" "$1"
}

# wp_cli_pin VERSION SHA512 — prints `<url> sha512:<hex>`; exits on a malformed value.
wp_cli_pin() {
	[[ $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "bad WP-CLI version '$1'"
	[[ $2 =~ ^[0-9a-f]{128}$ ]] || die "bad WP-CLI SHA-512 '$2'"
	printf '%s sha512:%s\n' "$(wp_cli_url "$1")" "$2"
}

# dockerfile_arg DOCKERFILE NAME — prints the default of the one `ARG NAME=…` line.
dockerfile_arg() {
	local values
	values=$(sed -n "s/^ARG $2=//p" "$1")
	[[ -n $values && $values != *$'\n'* ]] || die "$1 needs exactly one 'ARG $2=<value>' line"
	printf '%s\n' "$values"
}

# pins_of LOCK DOCKERFILE — prints `NAME URL PIN` per pinned download: LOCK's https rows
# (core zip included), then the Dockerfile's WP-CLI; a git row prints `NAME - -` (its
# repository is a build ARG, unknown here). Exits on a malformed row or ARG.
pins_of() {
	local row version sha pin
	[[ -f $1 ]] || die "missing lock $1"
	while IFS= read -r row; do
		parse_row "$row"
		case $SOURCE in
		https://*)
			[[ $CHECKSUM =~ ^sha256:[0-9a-f]{64}$ ]] || die "a zip needs a sha256: checksum ($SOURCE)"
			printf '%s %s %s\n' "$SLUG" "$SOURCE" "$CHECKSUM"
			;;
		git:*) printf '%s - -\n' "$SLUG" ;;
		core) ;;
		*) die "unknown source '$SOURCE' for $SLUG" ;;
		esac
	done < <(lock_rows_of "$1")
	# Called in $(…), which does not inherit errexit: stop on a bad ARG explicitly.
	version=$(dockerfile_arg "$2" WP_CLI_VERSION) || exit 1
	sha=$(dockerfile_arg "$2" WP_CLI_SHA512) || exit 1
	pin=$(wp_cli_pin "$version" "$sha") || exit 1
	printf 'wp-cli %s\n' "$pin"
}

# check_pin NAME URL PIN DIR — downloads URL into DIR and prints one result line (and the
# digests of a mismatch). Returns 0 match, 2 mismatch, 3 download failed, 1 the hash tool
# failed (an error, never reported as a mismatch).
check_pin() {
	local file="$4/download" actual rc=0
	rm -f -- "$file"
	download "$2" "$file" "${CHECK_CURL_LIMITS[@]}" || rc=$?
	if ((rc != 0)); then
		printf 'FAILED    %s %s (download failed, curl exit %s)\n' "$1" "$2" "$rc"
		return 3
	fi
	if ! got_data "$file"; then
		printf 'FAILED    %s %s (download failed, curl exit 0 without data)\n' "$1" "$2"
		return 3
	fi
	if ! actual=$(digest_of "$3" "$file"); then
		printf 'ERROR     %s %s (cannot hash it: %ssum failed)\n' "$1" "$2" "${3%%:*}"
		return 1
	fi
	if [[ $actual == "$3" ]]; then
		printf 'ok        %s %s\n' "$1" "$2"
		return 0
	fi
	printf 'MISMATCH  %s %s\n' "$1" "$2"
	pin_lines "$3" "$actual"
	return 2
}

# ---------------------------------------------------------------------------
# image stage
# ---------------------------------------------------------------------------

# setup_login_user — gives the base image's `ubuntu` (1000:1000) QA's extra groups; it is
# modified, never added.
setup_login_user() {
	[[ $(id -u "$LOGIN_USER") == "$LOGIN_UID" ]] || die "the base image has no $LOGIN_USER with UID $LOGIN_UID"
	groupadd -f lxd
	groupadd -f netdev
	usermod -aG root,www-data,lxd,netdev "$LOGIN_USER"
}

# install_core ROW_URL CHECKSUM — lays the WordPress core zip out as the site root.
install_core() {
	local tmp
	tmp=$(mktemp -d)
	fetch_zip "$1" "$2" "$tmp/core.zip"
	unzip -q "$tmp/core.zip" -d "$tmp/x"
	[[ -f $tmp/x/wordpress/wp-includes/version.php ]] || die "the core zip has no wordpress/ tree"
	[[ ! -e $SITE_PATH ]] || die "$SITE_PATH already exists"
	install -d "$(dirname "$SITE_PATH")"
	mv "$tmp/x/wordpress" "$SITE_PATH"
	rm -rf "$tmp"
}

# install_zip KIND SLUG URL CHECKSUM — unpacks a zip holding exactly one <slug>/ folder.
install_zip() {
	local tmp dest top
	dest="$SITE_PATH/wp-content/$1s"
	tmp=$(mktemp -d)
	fetch_zip "$3" "$4" "$tmp/x.zip"
	top=$(unzip -Z1 "$tmp/x.zip" | cut -d/ -f1 | sort -u)
	[[ $top == "$2" ]] || die "$3 must hold one top-level folder $2/ (has: ${top//$'\n'/ })"
	[[ ! -e $dest/$2 ]] || die "$1 $2 is already installed"
	unzip -q "$tmp/x.zip" -d "$dest"
	rm -rf "$tmp"
}

# tree_digest DIR — prints the SHA-256 of a manifest of DIR's files, sorted by path (C
# locale): one `f|x <sha256 of content> <path>` line per regular file (x: executable) and
# `l <sha256 of target> <path>` per symlink; directories count only through what they hold
# (git keeps no empty ones). A content digest, not a git object id: a commit id in the
# public lock could be searched on GitHub and name the helper's repository.
tree_digest() {
	(
		# $(…) does not inherit errexit: every failure must reach the pipeline's status.
		cd -- "$1" || exit 1
		find . -mindepth 1 ! -type d -print0 | LC_ALL=C sort -z |
			while IFS= read -r -d '' path; do
				[[ $path != *$'\n'* ]] || die "file name with a newline in $1"
				if [[ -L $path ]]; then
					printf 'l %s %s\n' "$(readlink -- "$path" | sha256sum | cut -d' ' -f1)" "$path"
				elif [[ -f $path ]]; then
					local kind=f
					if [[ -x $path ]]; then kind=x; fi
					printf '%s %s %s\n' "$kind" "$(sha256sum <"$path" | cut -d' ' -f1)" "$path"
				else
					die "unexpected file type: $1/$path"
				fi
			done | sha256sum | cut -d' ' -f1
	)
}

# install_git KIND SLUG ARG TAG CHECKSUM — clones TAG of the repository named by build ARG
# and checks the tree's `tree-sha256:<hex>` (tree_digest, .git removed). Returns 1 (left
# out) when ARG is empty.
install_git() {
	local url tmp digest
	[[ $3 =~ ^[A-Z][A-Z0-9_]*$ ]] || die "bad build ARG name '$3' for $2"
	url=${!3:-}
	if [[ -z $url ]]; then
		log "$1 $2 left out: build ARG $3 is empty"
		return 1
	fi
	[[ $5 =~ ^tree-sha256:[0-9a-f]{64}$ ]] || die "a git source needs a tree-sha256: checksum ($2)"
	tmp=$(mktemp -d)
	git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$4" -- "$url" "$tmp/src"
	rm -rf "$tmp/src/.git"
	digest=$(tree_digest "$tmp/src")
	[[ $digest == "${5#tree-sha256:}" ]] || die "$2 tag $4 has tree-sha256:$digest, not ${5#tree-sha256:}"
	mv "$tmp/src" "$SITE_PATH/wp-content/$1s/$2"
	rm -rf "$tmp"
}

# check_shipped KIND SLUG — a `core` source must already be in the core tree.
check_shipped() {
	local dir="$SITE_PATH/wp-content/$1s"
	[[ -d $dir/$2 || ($1 == plugin && -f $dir/$2.php) ]] || die "$1 $2 is not in the core zip"
}

# install_row ROW — installs one lock row and records it in the installed list.
install_row() {
	local tag arg
	parse_row "$1"
	if [[ $KIND == core ]]; then
		install_core "$SOURCE" "$CHECKSUM"
	elif [[ $SOURCE == core ]]; then
		check_shipped "$KIND" "$SLUG"
	elif [[ $SOURCE == https://* ]]; then
		install_zip "$KIND" "$SLUG" "$SOURCE" "$CHECKSUM"
	elif [[ $SOURCE =~ ^git:([A-Z][A-Z0-9_]*):([^:]+)$ ]]; then
		arg=${BASH_REMATCH[1]} tag=${BASH_REMATCH[2]}
		install_git "$KIND" "$SLUG" "$arg" "$tag" "$CHECKSUM" || return 0
	else
		die "unknown source '$SOURCE' for $SLUG"
	fi
	printf '%s %s %s %s\n' "$KIND" "$SLUG" "$VERSION" "$STATUS" >>"$INSTALLED"
}

# write_vhost — installs the nginx vhost with the site root and makes it the only site.
write_vhost() {
	sed "s|@QA_SITE_PATH@|$SITE_PATH|" /etc/nginx/sites-available/apvm-qa >/etc/nginx/sites-available/apvm-qa.tmp
	mv /etc/nginx/sites-available/apvm-qa.tmp /etc/nginx/sites-available/apvm-qa
	rm -f /etc/nginx/sites-enabled/default
	ln -sfn ../sites-available/apvm-qa /etc/nginx/sites-enabled/apvm-qa
}

# cmd_image — the build-time stage. The core row must come first (the others install
# into its tree).
cmd_image() {
	local row lock first=1
	check_site_path
	# lock_rows runs in a process substitution, where its own check could not stop this.
	for lock in "${LOCKS[@]}"; do [[ -f $lock ]] || die "missing lock $lock"; done
	setup_login_user
	# COPY --chmod gave the directory the files' 0644; the login user reads these lists.
	chmod 0755 "$SHARE_DIR"
	: >"$INSTALLED"
	while IFS= read -r row; do
		parse_row "$row"
		if ((first)) && [[ $KIND != core ]]; then die "the first lock row must be the core"; fi
		if ((!first)) && [[ $KIND == core ]]; then die "only the first lock row may be the core"; fi
		first=0
		install_row "$row"
	done < <(lock_rows)
	((!first)) || die "the locks hold no rows"
	# WP-CLI provisions as the owner at first start; QA's modes come after (apply_modes).
	chown -R "$OWNER:$OWNER" "$SITE_PATH"
	write_vhost
}

# ---------------------------------------------------------------------------
# start stage
# ---------------------------------------------------------------------------

# install_authorized_key — trusts $APVM_E2E_AUTHORIZED_KEY for the login user.
install_authorized_key() {
	local key=${APVM_E2E_AUTHORIZED_KEY:-} home
	[[ $key =~ ^(ssh-|ecdsa-|sk-)[^[:space:]]+\ [A-Za-z0-9+/=]+ && $key != *$'\n'* ]] ||
		die "APVM_E2E_AUTHORIZED_KEY must hold one OpenSSH public key; start the mirror with harness.sh up --qa"
	home=$(getent passwd "$LOGIN_USER" | cut -d: -f6)
	install -d -o "$LOGIN_USER" -g "$LOGIN_USER" -m 0700 "$home/.ssh"
	printf '%s\n' "$key" >"$home/.ssh/authorized_keys"
	chown "$LOGIN_USER:$LOGIN_USER" "$home/.ssh/authorized_keys"
	chmod 0600 "$home/.ssh/authorized_keys"
}

# wp_owner ARG... — runs WP-CLI on the site as www-data, with a private HOME and no user
# config or packages, so provisioning leaves nothing in www-data's real home.
wp_owner() {
	local home="$STATE_DIR/home"
	install -d -o "$OWNER" -g "$OWNER" -m 0700 "$home"
	runuser -u "$OWNER" -g "$OWNER" -- env HOME="$home" WP_CLI_CONFIG_PATH=/dev/null \
		wp --path="$SITE_PATH" --skip-packages "$@"
}

# create_database PASSWORD — creates the database and its user, (re)setting the password
# so a retried first start matches the new wp-config.php. SQL goes over stdin.
create_database() {
	mysql <<SQL
CREATE DATABASE IF NOT EXISTS \`$DB_NAME\` CHARACTER SET utf8mb4;
CREATE USER IF NOT EXISTS '$DB_USER'@'localhost' IDENTIFIED BY '$1';
ALTER USER '$DB_USER'@'localhost' IDENTIFIED BY '$1';
GRANT ALL PRIVILEGES ON \`$DB_NAME\`.* TO '$DB_USER'@'localhost';
SQL
}

# write_wp_config PASSWORD — writes wp-config.php (fresh salts) with QA's non-secret
# constants (plan §3.7); never the license constants.
write_wp_config() {
	wp_owner config create --dbname="$DB_NAME" --dbuser="$DB_USER" --dbpass="$1" --dbhost=localhost \
		--dbcharset=utf8mb4 --dbcollate= --locale=en_US --skip-check --force --quiet
	wp_owner config set WP_DEBUG true --raw --quiet
	wp_owner config set WP_DEBUG_LOG true --raw --quiet
	wp_owner config set WP_DEBUG_DISPLAY false --raw --quiet
	wp_owner config set FS_METHOD direct --quiet
	wp_owner config set DISABLE_WP_CRON true --raw --quiet
}

# install_wordpress — installs the site (admin ID 1, subscriber ID 2, random passwords
# never printed) and sets QA's options.
install_wordpress() {
	wp_owner core install --url="http://127.0.0.1:$APVM_E2E_QA_HTTP_PORT" --title='APVM QA mirror' \
		--admin_user=admin --admin_password="$(random_secret)" --admin_email=admin@example.test --skip-email
	if ! wp_owner user get 2 --field=ID >/dev/null 2>&1; then
		wp_owner user create subscriber subscriber@example.test --role=subscriber \
			--user_pass="$(random_secret)" --porcelain >/dev/null
	fi
	[[ $(wp_owner user get subscriber --field=ID) == 2 ]] || die "the subscriber is not user 2"
	wp_owner option update timezone_string '' --quiet
	wp_owner option update gmt_offset 0 --quiet
	wp_owner rewrite structure "$PERMALINKS" --quiet
	wp_owner option update wp_beta_tester "$BETA_TESTER_OPTION" --format=json --quiet
}

# apply_statuses — activates what the installed list marks active, then checks every
# installed entry's version and status against it.
apply_statuses() {
	local kind slug version status plugins themes listed
	while read -r kind slug version status; do
		[[ $kind != core && $status == active ]] || continue
		wp_owner "$kind" activate "$slug" --quiet
	done <"$INSTALLED"
	plugins=$(wp_owner plugin list --fields=name,version,status --format=csv --skip-update-check)
	themes=$(wp_owner theme list --fields=name,version,status --format=csv --skip-update-check)
	while read -r kind slug version status; do
		case $kind in
		plugin) listed=$plugins ;;
		theme) listed=$themes ;;
		*) continue ;;
		esac
		grep -qxF "$slug,$version,$status" <<<"$listed" ||
			die "$kind $slug is not '$version,$status' as the lock says; WP-CLI lists: $(grep "^$slug," <<<"$listed" || echo nothing)"
	done <"$INSTALLED"
}

# link_db_dropin — QA's db.php is a symlink to Query Monitor's copy: made only when absent
# (Query Monitor's activation may have made it); a regular file there fails the start.
link_db_dropin() {
	local dropin="$SITE_PATH/wp-content/db.php"
	local qm_copy="$SITE_PATH/wp-content/plugins/query-monitor/wp-content/db.php"
	[[ -f $qm_copy ]] || die "Query Monitor's db.php is missing ($qm_copy)"
	[[ -e $dropin || -L $dropin ]] || ln -s "$qm_copy" "$dropin"
	[[ -L $dropin ]] || die "$dropin is not a symlink"
}

# apply_modes — QA's owners and modes (plan §3.7): www-data:www-data and 0777 everywhere
# (GNU chmod -R leaves symlinks alone), debug.log as PHP-FPM created it (0644).
apply_modes() {
	install -d "$SITE_PATH/wp-content/mu-plugins" "$SITE_PATH/wp-content/upgrade" "$SITE_PATH/wp-content/uploads"
	chown -R -h "$OWNER:$OWNER" "$SITE_PATH"
	chmod -R 0777 "$SITE_PATH"
	install -m 0644 -o "$OWNER" -g "$OWNER" /dev/null "$SITE_PATH/wp-content/debug.log"
	restore_parent_modes
}

# restore_parent_modes — /var/www/html www-data:www-data 0777, /var/www root:root 0777.
restore_parent_modes() {
	chown "$OWNER:$OWNER" /var/www/html
	chmod 0777 /var/www/html
	chown root:root /var/www
	chmod 0777 /var/www
}

# take_snapshot — saves the site's files and database for `reset`.
take_snapshot() {
	install -d -m 0700 "$SNAPSHOT_DIR"
	rsync -a --delete "$SITE_PATH/" "$SNAPSHOT_DIR/tree/"
	mysqldump --single-transaction --add-drop-database --databases "$DB_NAME" >"$SNAPSHOT_DIR/db.sql.partial"
	mv "$SNAPSHOT_DIR/db.sql.partial" "$SNAPSHOT_DIR/db.sql"
}

# provision — the first start: every step is idempotent, so a start that failed midway
# is simply retried by the next one (the marker is written last).
provision() {
	local password
	log "provisioning the site at $SITE_PATH"
	password=$(random_secret)
	create_database "$password"
	write_wp_config "$password"
	install_wordpress
	apply_statuses
	link_db_dropin
	apply_modes
	take_snapshot
	touch "$PROVISIONED"
}

# cmd_start — the container-start stage (after MySQL answers; see entrypoint.sh).
cmd_start() {
	check_site_path
	if ! [[ ${APVM_E2E_QA_HTTP_PORT:-} =~ ^[1-9][0-9]{0,4}$ ]] || ((APVM_E2E_QA_HTTP_PORT > 65535)); then
		die "APVM_E2E_QA_HTTP_PORT must be a port number in 1-65535"
	fi
	install -d -m 0755 /run/sshd
	install_authorized_key
	ssh-keygen -A
	install -d -m 0755 "$STATE_DIR"
	[[ -f $PROVISIONED ]] || provision
}

# ---------------------------------------------------------------------------
# reset, health
# ---------------------------------------------------------------------------

# restore_site — puts the files (owners and modes included) and the database back to the
# snapshot. Never writes through a symlink: a check may have replaced the site root.
restore_site() {
	[[ -f $SNAPSHOT_DIR/db.sql ]] || die "the site has no snapshot yet"
	[[ ! -L $(dirname "$SITE_PATH") ]] || die "parent of $SITE_PATH is a symlink; refusing to restore"
	if [[ -L $SITE_PATH ]]; then rm -f -- "$SITE_PATH"; fi
	# rsync compares size and mtime: enough here, because no check forges an mtime.
	rsync -a --delete "$SNAPSHOT_DIR/tree/" "$SITE_PATH/"
	mysql <"$SNAPSHOT_DIR/db.sql"
	restore_parent_modes
}

# restore_shared_state — undoes what checks may change outside the site tree.
restore_shared_state() {
	local user home
	for user in "$LOGIN_USER" "$OWNER" root; do
		home=$(getent passwd "$user" | cut -d: -f6)
		rm -rf -- "${home:?}/.wp-cli"
	done
	rm -rf /run/sudo/ts/*
	find /tmp -mindepth 1 -maxdepth 1 \
		\( -name 'apvm.*' -o -name 'apvm-lock-*' -o -name 'apvm-e2e-*' \) -exec rm -rf -- {} +
}

# cmd_reset — restores the site and the shared state.
cmd_reset() {
	check_site_path
	restore_site
	restore_shared_state
}

# pid_is FILE NAME — true when FILE holds the PID of a running process named NAME (a
# stale pid file whose number was reused by another process does not count).
pid_is() {
	local pid
	[[ -s $1 ]] || return 1
	pid=$(cat "$1")
	[[ $pid =~ ^[0-9]+$ && $(cat "/proc/$pid/comm" 2>/dev/null) == "$2" ]]
}

# cmd_health — true once started, sshd, nginx and php-fpm8.5 run and WordPress answers
# 200 (the Host header matches `home`; without it the canonical redirect answers 301).
cmd_health() {
	[[ -f $RUN_DIR/ready ]] && pid_is /run/sshd.pid sshd && pid_is /run/nginx.pid nginx &&
		pid_is /run/php/php8.5-fpm.pid php-fpm8.5 &&
		[[ $(curl -s -o /dev/null -w '%{http_code}' --max-time 4 \
			-H "Host: 127.0.0.1:${APVM_E2E_QA_HTTP_PORT:-}" http://127.0.0.1/) == 200 ]]
}

# ---------------------------------------------------------------------------
# wp-cli, check-pins
# ---------------------------------------------------------------------------

# cmd_wp_cli — installs WP-CLI from the build ARGs WP_CLI_VERSION and WP_CLI_SHA512.
cmd_wp_cli() {
	local pin
	pin=$(wp_cli_pin "${WP_CLI_VERSION:-}" "${WP_CLI_SHA512:-}")
	fetch_pinned "${pin% *}" "${pin#* }" /usr/local/bin/wp
	chmod 0755 /usr/local/bin/wp
}

# cmd_check_pins [LOCK DOCKERFILE] — checks every pin (pins_of) against upstream. Exit 1
# any error (hash tool), else 2 any mismatch (download failures listed too), else 3 any
# download failure, else 0.
cmd_check_pins() {
	local here pins tmp name url pin rc mismatched=0 failed=0 errors=0
	(($# == 0 || $# == 2)) || die "usage: apvm-qa check-pins [LOCK DOCKERFILE]"
	here=$(dirname -- "${BASH_SOURCE[0]}")
	pins=$(pins_of "${1:-$here/plugins.lock}" "${2:-$here/Dockerfile}")
	tmp=$(mktemp -d)
	# shellcheck disable=SC2064 # expand now: tmp is local
	trap "rm -rf -- $(printf '%q' "$tmp")" EXIT
	while read -r name url pin; do
		if [[ $url == - ]]; then
			printf 'skip      %s (git source: its repository is a build ARG)\n' "$name"
			continue
		fi
		rc=0
		check_pin "$name" "$url" "$pin" "$tmp" || rc=$?
		case $rc in
		0) ;;
		1) errors=$((errors + 1)) ;;
		2) mismatched=$((mismatched + 1)) ;;
		3) failed=$((failed + 1)) ;;
		*) die "check_pin returned $rc" ;;
		esac
	done <<<"$pins"
	printf 'check-pins: %s mismatched, %s failed to download\n' "$mismatched" "$failed"
	if ((errors)); then die "$errors pin(s) could not be hashed"; fi
	if ((mismatched)); then return 2; fi
	if ((failed)); then return 3; fi
}

main() {
	local command=${1:-}
	[[ $# -gt 0 ]] && shift
	case $command in
	image) cmd_image ;;
	start) cmd_start ;;
	reset) cmd_reset ;;
	health) cmd_health ;;
	wp-cli) cmd_wp_cli ;;
	check-pins) cmd_check_pins "$@" ;;
	*) die "usage: apvm-qa image | start | reset | health | wp-cli | check-pins [LOCK DOCKERFILE]" ;;
	esac
}

# Tests source this file with APVM_QA_LIB=1 to call single functions.
[[ ${APVM_QA_LIB:-} == 1 ]] || main "$@"
