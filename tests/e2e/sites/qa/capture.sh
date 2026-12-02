#!/bin/sh
# shellcheck shell=sh
#
# capture.sh — read-only, sanitized facts of the shared QA site (plan §3.7, P13.2).
#
#   ssh "$APVM_QA_SSH_ALIAS" sh -s -- "$APVM_QA_SITE_PATH" [KIND:SLUG…] < capture.sh
#   sh capture.sh --self-test < FIXTURE   # the self-check alone (tests/self-test.sh)
#   sh capture.sh --slugs                 # the fixed slug set, one KIND:SLUG per line
#
# KIND is `plugin` or `theme`; without slugs the fixed set below is used. Prints sorted
# `class.key=value` lines: `contract.*` (the mirror's baseline, facts.txt) and `info.*`
# (recorded only). The key is the text before the first `=`. Nothing is printed until
# the self-check passed; it refuses host names, addresses, the site path, emails, long
# tokens and every secret value of wp-config.php (README.md, "Self-check").
#
# Exit: 0 ok · 1 usage or runtime error · 3 self-check failed · 4 owner identity refused.
# stdout is empty unless the exit is 0; stderr names checks, literals and keys, never values.
#
# Read-only by construction: no temp files and no heredocs (a shell may back them with
# files); WP-CLI runs only as the files' owner, never loads plugins, themes or packages
# and never checks for updates; values that identify the host or are secret live only in
# shell variables (never in an external command's argv, never printed).
#
# POSIX sh, dash-safe: no `local`, no arrays; globals are prefixed per function.

set -u
set -f
LC_ALL=C
export LC_ALL

NL='
'
TAB=$(printf '\t')
EXIT_CHECK=3
EXIT_OWNER=4

# Whole-token separators: every byte but NUL, newline and `[A-Za-z0-9_-]`, so a host in
# `"host"`, `root@host` or `host.sock` is still a token (built once, by arithmetic).
# \001 and \177 are left out: bash uses them as internal quoting markers, never splits on
# them and mis-matches quoted case patterns while they are in IFS; split_safe maps both
# to spaces instead.
_fmt=''
_i=1
while [ "$_i" -le 255 ]; do
	case $_i in
	1 | 10 | 45 | 4[89] | 5[0-7] | 6[5-9] | [7-8][0-9] | 90 | 95 | 9[7-9] | 1[01][0-9] | 12[0-2] | 127) ;;
	*) _fmt="$_fmt\\$((_i / 64))$((_i / 8 % 8))$((_i % 8))" ;;
	esac
	_i=$((_i + 1))
done
# shellcheck disable=SC2059 # the format is the octal escapes built above.
SEPS=$(printf "$_fmt")
# The bytes split_safe maps to spaces (see SEPS).
CTL_A=$(printf '\001')
CTL_DEL=$(printf '\177')

# The fixed slug set (P13.1's plugins.lock holds the same; P13.3 compares them).
QA_PLUGINS='akismet hello query-monitor wordpress-beta-tester transients-manager wp-rollback mainwp-child backwpup-helper'
QA_THEMES='twentytwentyfive twentytwentyfour twentytwentythree ipsum'
# Constants whose values may be output (§3.7); DB_HOST only as db.host_local=yes|no.
NON_SECRET='WP_DEBUG WP_DEBUG_LOG WP_DEBUG_DISPLAY FS_METHOD DISABLE_WP_CRON DISALLOW_FILE_MODS DISALLOW_FILE_EDIT WP_CACHE WP_PLUGIN_DIR WP_CONTENT_DIR DB_CHARSET DB_COLLATE DB_HOST'
# Low-entropy constants checked as whole tokens (as substrings they fail every capture).
TOKEN_CONSTANTS='DB_NAME DB_USER'
# Constants every wp-config.php defines; a missing one means the check would be blind.
REQUIRED_CONSTANTS='DB_NAME DB_USER DB_PASSWORD'
# The PHP-FPM that serves the site (§3.7); a QA move to another version is a re-sync.
WEB_FPM=php-fpm8.5
WEB_POOL=/etc/php/8.5/fpm/pool.d/www.conf
INI_KEYS='memory_limit post_max_size upload_max_filesize max_execution_time max_input_vars display_errors log_errors date.timezone disable_functions open_basedir opcache.enable opcache.enable_cli opcache.validate_timestamps opcache.revalidate_freq opcache.jit opcache.memory_consumption opcache.interned_strings_buffer opcache.max_accelerated_files'
POOL_KEYS='user group listen listen.owner listen.group listen.mode pm pm.max_children'
TOOLS="stat mktemp df sha256sum shasum openssl runuser timeout unzip zip rsync tar git curl php $WEB_FPM wp sudo"
# Site-relative paths whose owner:group:mode is recorded (never anything inside uploads).
MODE_PATHS='. wp-config.php wp-content wp-content/plugins wp-content/themes wp-content/uploads wp-content/upgrade wp-content/mu-plugins wp-content/db.php'

# A glob matching 20 ASCII alphanumerics in a row (a `.version` value must not hold one).
ALNUM20=''
_i=0
while [ "$_i" -lt 20 ]; do
	ALNUM20="${ALNUM20}[A-Za-z0-9]"
	_i=$((_i + 1))
done

# --- small helpers -------------------------------------------------------------------

# die MESSAGE — prints `capture: MESSAGE` on stderr and exits 1 (main shell only).
die() {
	printf 'capture: %s\n' "$1" >&2
	exit 1
}

# in_list WORD LIST — true when WORD is one of the space-separated words of LIST.
in_list() {
	case " $2 " in *" $1 "*) return 0 ;; esac
	return 1
}

# major_minor VERSION — prints `M.N` of a package or program version (an epoch like
# `1:` is dropped); prints nothing when VERSION does not start with digits.digits.
major_minor() {
	_mm_v=${1#[0-9]*:}
	_mm_major=${_mm_v%%.*}
	case $_mm_v in *.*) ;; *) return 0 ;; esac
	_mm_rest=${_mm_v#*.}
	_mm_minor=${_mm_rest%%[!0-9]*}
	case $_mm_major in '' | *[!0-9]*) return 0 ;; esac
	[ -n "$_mm_minor" ] || return 0
	printf '%s.%s' "$_mm_major" "$_mm_minor"
}

# pad_mode MODE — prints a `stat %a` mode with at least four digits (`777` → `0777`).
pad_mode() {
	case ${#1} in
	1) printf '000%s' "$1" ;;
	2) printf '00%s' "$1" ;;
	3) printf '0%s' "$1" ;;
	*) printf '%s' "$1" ;;
	esac
}

# trim_leading TEXT — prints TEXT without its leading spaces and tabs.
trim_leading() {
	printf '%s' "${1#"${1%%[!" $TAB"]*}"}"
}

# --- output buffer -------------------------------------------------------------------

OUT=''

# emit KEY VALUE — appends `KEY=VALUE` to the output buffer. A newline in either would
# break the line format, so it is a runtime error (exit 1), never silently joined.
emit() {
	case "$1$2" in *"$NL"*) die "a value of $1 holds a newline" ;; esac
	OUT="$OUT$1=$2$NL"
}

# emit_lines TEXT — appends each `key=value` line of TEXT through emit.
emit_lines() {
	_el_ifs=$IFS
	IFS=$NL
	for _el_line in $1; do
		IFS=$_el_ifs
		case $_el_line in *=*) ;; *) die "malformed fact line" ;; esac
		emit "${_el_line%%=*}" "${_el_line#*=}"
	done
	IFS=$_el_ifs
}

# --- forbidden literals --------------------------------------------------------------
# Kept as numbered shell variables LIT_{CLASS,NAME,VALUE}_<n>; only builtins touch them.

LIT_N=0

# has_separator VALUE — true when VALUE holds a byte outside `[A-Za-z0-9_-]`.
has_separator() {
	case $1 in *[!A-Za-z0-9_-]*) return 0 ;; esac
	return 1
}

# lit_add CLASS NAME VALUE — records a forbidden literal (CLASS `token` or `substring`).
# Empty values are skipped; a multi-line value is recorded line by line (substrings,
# as an output line can hold only one); a token literal holding a separator could
# never equal a token, so it is recorded as a substring (FQDNs, IPv4 addresses).
lit_add() {
	[ -n "$3" ] || return 0
	case $3 in *"$NL"*)
		_la_ifs=$IFS
		IFS=$NL
		for _la_line in $3; do
			lit_add substring "$2" "$_la_line"
		done
		IFS=$_la_ifs
		return 0
		;;
	esac
	_la_class=$1
	if [ "$_la_class" = token ] && has_separator "$3"; then
		_la_class=substring
	fi
	eval "LIT_CLASS_$LIT_N=\$_la_class LIT_NAME_$LIT_N=\$2 LIT_VALUE_$LIT_N=\$3"
	LIT_N=$((LIT_N + 1))
}

# lit_add_siteurl URL — the siteurl host as a literal and, for a domain name, its
# registrable domain (the last two labels) as a substring, so sibling vhosts count too.
lit_add_siteurl() {
	_ls_host=$(url_host "$1")
	lit_add token siteurl-host "$_ls_host"
	case $_ls_host in *.*) ;; *) return 0 ;; esac       # a single label
	case $_ls_host in *:*) return 0 ;; esac             # IPv6
	case $_ls_host in *[!0-9.]*) ;; *) return 0 ;; esac # IPv4
	_ls_rest=${_ls_host%.*}
	lit_add substring siteurl-domain "${_ls_rest##*.}.${_ls_host##*.}"
}

# lit_add_constant NAME VALUE — classifies a wp-config.php constant: allowlisted names
# are not literals, DB_NAME/DB_USER are whole tokens, everything else is a substring.
lit_add_constant() {
	in_list "$1" "$NON_SECRET" && return 0
	if in_list "$1" "$TOKEN_CONSTANTS"; then
		lit_add token "$1" "$2"
	else
		lit_add substring "$1" "$2"
	fi
}

# split_safe TEXT — sets SPLIT_SAFE to TEXT with every \001 and \177 byte replaced by a
# space, so bash splits on them like the other separators (builtins only, no subshell).
split_safe() {
	SPLIT_SAFE=$1
	while :; do
		case $SPLIT_SAFE in
		*"$CTL_A"*) SPLIT_SAFE=${SPLIT_SAFE%%"$CTL_A"*}' '${SPLIT_SAFE#*"$CTL_A"} ;;
		*"$CTL_DEL"*) SPLIT_SAFE=${SPLIT_SAFE%%"$CTL_DEL"*}' '${SPLIT_SAFE#*"$CTL_DEL"} ;;
		*) return 0 ;;
		esac
	done
}

# line_has_token LINE VALUE — true when a token of LINE (split on SEPS, no globbing as
# `set -f` is on) is VALUE or holds it as a `-`-joined part (`V-*`, `*-V`, `*-V-*`), so
# a host in `host-fpm.sock` or `php-host` still matches; `_` and letters do not join.
line_has_token() {
	split_safe "$1"
	_lt_ifs=$IFS
	IFS=$SEPS
	for _lt_tok in $SPLIT_SAFE; do
		IFS=$_lt_ifs # the words are split already; patterns match under the usual IFS
		case $_lt_tok in
		"$2" | "$2"-* | *-"$2" | *-"$2"-*) return 0 ;;
		esac
	done
	IFS=$_lt_ifs
	return 1
}

# literal_in CLASS TEXT VALUE — true when VALUE occurs in TEXT under CLASS's rule.
# (check_literals passes only a line's value for whole tokens: keys are built from fixed
# names and the requested slugs, and a short DB_USER such as `wp` is a key token or part
# of one, as in `wp-content`.)
literal_in() {
	if [ "$1" = token ]; then
		line_has_token "$2" "$3"
		return
	fi
	case $2 in *"$3"*) return 0 ;; esac
	return 1
}

# report_key LINE — prints LINE's key for stderr, `<withheld>` when the key itself holds
# a literal and `<no key>` when LINE has no `=`.
report_key() {
	case $1 in *=*) ;; *)
		printf '<no key>'
		return
		;;
	esac
	_rk_key=${1%%=*}
	_rk_class='' _rk_value='' # set by eval below
	_rk_i=0
	while [ "$_rk_i" -lt "$LIT_N" ]; do
		eval "_rk_class=\$LIT_CLASS_$_rk_i _rk_value=\$LIT_VALUE_$_rk_i"
		if literal_in "$_rk_class" "$_rk_key" "$_rk_value"; then
			printf '<withheld>'
			return
		fi
		_rk_i=$((_rk_i + 1))
	done
	printf '%s' "$_rk_key"
}

# fail_line WHAT LINE — reports a self-check failure for LINE (WHAT names the check).
fail_line() {
	printf 'capture: self-check: %s in key %s\n' "$1" "$(report_key "$2")" >&2
}

# --- self-check ----------------------------------------------------------------------

# check_literals LINES — fails (1) when any line holds a forbidden literal.
check_literals() {
	_cl_rc=0
	_cl_class='' _cl_name='' _cl_value='' # set by eval below
	_cl_ifs=$IFS
	IFS=$NL
	for _cl_line in $1; do
		IFS=$_cl_ifs
		_cl_i=0
		while [ "$_cl_i" -lt "$LIT_N" ]; do
			eval "_cl_class=\$LIT_CLASS_$_cl_i _cl_name=\$LIT_NAME_$_cl_i _cl_value=\$LIT_VALUE_$_cl_i"
			_cl_text=$_cl_line
			[ "$_cl_class" != token ] || _cl_text=${_cl_line#*=}
			if literal_in "$_cl_class" "$_cl_text" "$_cl_value"; then
				fail_line "literal $_cl_name" "$_cl_line"
				_cl_rc=1
			fi
			_cl_i=$((_cl_i + 1))
		done
	done
	IFS=$_cl_ifs
	return $_cl_rc
}

# version_ok VALUE — true for `^[0-9][0-9A-Za-z.+:~-]{0,63}$` with no `::` and no run of
# 20 alphanumerics.
version_ok() {
	case $1 in [0-9]*) ;; *) return 1 ;; esac
	[ "${#1}" -le 64 ] || return 1
	case $1 in *[!0-9A-Za-z.+:~-]* | *::*) return 1 ;; esac
	# Unquoted on purpose: ALNUM20 is a pattern.
	# shellcheck disable=SC2254
	case $1 in *$ALNUM20*) return 1 ;; esac
	return 0
}

# is_version_line LINE — true when LINE's key ends in `.version`.
is_version_line() {
	case ${1%%=*} in *.version) return 0 ;; esac
	return 1
}

# check_versions LINES — fails (1) when a `.version` value breaks version_ok.
check_versions() {
	_cv_rc=0
	_cv_ifs=$IFS
	IFS=$NL
	for _cv_line in $1; do
		IFS=$_cv_ifs
		is_version_line "$_cv_line" || continue
		version_ok "${_cv_line#*=}" && continue
		fail_line 'version format' "$_cv_line"
		_cv_rc=1
	done
	IFS=$_cv_ifs
	return $_cv_rc
}

# non_version_lines LINES — prints the lines whose key does not end in `.version`.
non_version_lines() {
	_nv_ifs=$IFS
	IFS=$NL
	for _nv_line in $1; do
		is_version_line "$_nv_line" || printf '%s\n' "$_nv_line"
	done
	IFS=$_nv_ifs
}

# check_pattern NAME ERE LINES — fails (1) when ERE matches a line, or when grep errs
# (fail closed). The lines reach grep on stdin; only fixed patterns are in its argv.
check_pattern() {
	_cp_hits=$(printf '%s\n' "$3" | grep -E -e "$2" 2>/dev/null)
	_cp_status=$?
	if [ "$_cp_status" -gt 1 ]; then
		printf 'capture: self-check: pattern %s could not run\n' "$1" >&2
		return 1
	fi
	[ "$_cp_status" = 0 ] || return 0
	_cp_ifs=$IFS
	IFS=$NL
	for _cp_line in $_cp_hits; do
		IFS=$_cp_ifs
		fail_line "pattern $1" "$_cp_line"
	done
	IFS=$_cp_ifs
	return 1
}

# check_patterns LINES — the address, email and token patterns on non-version lines.
check_patterns() {
	_cps_lines=$(non_version_lines "$1")
	[ -n "$_cps_lines" ] || return 0
	_cps_rc=0
	check_pattern ipv4 '(^|[^0-9.])([0-9]{1,3}\.){3}[0-9]{1,3}([^0-9.]|$)' "$_cps_lines" || _cps_rc=1
	check_pattern ipv6 '([0-9A-Fa-f]{1,4}:){7}[0-9A-Fa-f]{1,4}' "$_cps_lines" || _cps_rc=1
	check_pattern ipv6-short '[0-9A-Fa-f]{1,4}::|::[0-9A-Fa-f]{1,4}' "$_cps_lines" || _cps_rc=1
	check_pattern email '[^[:space:]@]+@[^[:space:]@]+\.[A-Za-z]{2,}' "$_cps_lines" || _cps_rc=1
	check_pattern token '[A-Za-z0-9_-]{32,}' "$_cps_lines" || _cps_rc=1
	return $_cps_rc
}

# self_check LINES — runs every check; returns 0, or EXIT_CHECK after reporting each
# failure on stderr.
self_check() {
	_sc_rc=0
	check_literals "$1" || _sc_rc=$EXIT_CHECK
	check_versions "$1" || _sc_rc=$EXIT_CHECK
	check_patterns "$1" || _sc_rc=$EXIT_CHECK
	return $_sc_rc
}

# finish — sorts the buffer, runs the self-check and prints the lines only when it
# passed; exits with the self-check's status.
finish() {
	_fin_sorted=$(printf '%s' "$OUT" | sort -u)
	self_check "$_fin_sorted" || exit $EXIT_CHECK
	[ -z "$_fin_sorted" ] || printf '%s\n' "$_fin_sorted"
	exit 0
}

# --- sudo -n -l ----------------------------------------------------------------------

# sudo_header LINE — prints LINE with the host after its last ` on ` replaced by
# `<host>` (`… on <host>:`); prints nothing for any other line.
sudo_header() {
	case $1 in
	'Matching Defaults entries for '*' on '*: | 'User '*' may run the following commands on '*:)
		printf '%s on <host>:' "${1% on *}"
		;;
	esac
}

# emit_sudo_list TEXT — emits `sudo -n -l` output as contract.sudo.* lines: the two
# headers (host sanitized) and each indented entry, numbered per section.
emit_sudo_list() {
	_sl_section=''
	_sl_n=0
	_sl_ifs=$IFS
	IFS=$NL
	for _sl_line in $1; do
		IFS=$_sl_ifs
		case $_sl_line in
		'Matching Defaults entries for '*)
			_sl_section=defaults
			_sl_n=0
			emit contract.sudo.header.defaults "$(sudo_header "$_sl_line")"
			;;
		'Runas and Command-specific defaults for '*)
			_sl_section=cmd_defaults
			_sl_n=0
			emit contract.sudo.header.cmd_defaults "$_sl_line" # names no host
			;;
		'User '*)
			_sl_section=rule
			_sl_n=0
			emit contract.sudo.header.rules "$(sudo_header "$_sl_line")"
			;;
		' '* | "$TAB"*)
			[ -n "$_sl_section" ] || continue
			_sl_n=$((_sl_n + 1))
			emit "contract.sudo.$_sl_section.$_sl_n" "$(trim_leading "$_sl_line")"
			;;
		esac
	done
	IFS=$_sl_ifs
}

# --- self-test mode ------------------------------------------------------------------

# self_test_mode — reads a fixture on stdin and runs the self-check on it, like a
# capture would. Fixture lines: `@token NAME VALUE`, `@substr NAME VALUE` and
# `@const NAME VALUE` (the unlisted-constant path) and `@siteurl URL` add literals (VALUE is the rest of
# the line, may be empty or start with `-`); `@sudo LINE` feeds the sudo -n -l parser;
# `#` lines and empty lines are skipped; every other line is an output line.
self_test_mode() {
	_st_sudo=''
	while IFS= read -r _st_raw || [ -n "$_st_raw" ]; do
		case $_st_raw in '' | '#'*) continue ;; esac
		case $_st_raw in
		'@sudo '*)
			_st_sudo="$_st_sudo${_st_raw#@sudo }$NL"
			continue
			;;
		@*) ;;
		*)
			OUT="$OUT$_st_raw$NL"
			continue
			;;
		esac
		_st_tag=${_st_raw%% *}
		_st_after=''
		case $_st_raw in *' '*) _st_after=${_st_raw#* } ;; esac
		_st_name=${_st_after%% *}
		_st_value=''
		case $_st_after in *' '*) _st_value=${_st_after#* } ;; esac
		case $_st_tag in
		@token) lit_add token "$_st_name" "$_st_value" ;;
		@substr) lit_add substring "$_st_name" "$_st_value" ;;
		@const) lit_add_constant "$_st_name" "$_st_value" ;;
		@siteurl) lit_add_siteurl "$_st_name" ;;
		*) die "unknown fixture directive" ;;
		esac
	done
	[ -z "$_st_sudo" ] || emit_sudo_list "$_st_sudo"
	finish
}

# --- capture: system facts (login user, no sudo) ---------------------------------------

# os_release_value NAME — prints NAME's unquoted value from /etc/os-release.
os_release_value() {
	[ -r /etc/os-release ] || return 0
	while IFS= read -r _or_line; do
		case $_or_line in
		"$1="*)
			_or_v=${_or_line#*=}
			_or_v=${_or_v#\"}
			printf '%s' "${_or_v%\"}"
			return 0
			;;
		esac
	done </etc/os-release
}

# pkg_version PACKAGE — prints an installed Debian package's version, or nothing.
pkg_version() {
	_pv=$(dpkg-query -W -f='${db:Status-Status} ${Version}' "$1" 2>/dev/null) || return 0
	case $_pv in 'installed '*) printf '%s' "${_pv#installed }" ;; esac
}

# emit_version NAME FULL — emits contract.NAME.version (major.minor) and
# info.NAME.version (FULL); contract.NAME.present=no when FULL is empty.
emit_version() {
	if [ -z "$2" ]; then
		emit "contract.$1.present" no
		return
	fi
	emit "contract.$1.version" "$(major_minor "$2")"
	emit "info.$1.version" "$2"
}

# gather_versions — OS, web server, database, SSH and sudo versions.
gather_versions() {
	emit contract.os.id "$(os_release_value ID)"
	emit contract.os.version "$(major_minor "$(os_release_value VERSION_ID)")"
	_gv_point=$(os_release_value VERSION)
	emit info.os.version "${_gv_point%% *}"
	emit info.kernel.version "$(uname -r)"
	emit info.os.arch "$(uname -m)"
	emit contract.bin_sh "$(readlink /bin/sh)"
	emit_version nginx "$(pkg_version nginx)"
	emit_version openssh "$(pkg_version openssh-server)"
	emit_version sudo "$(pkg_version sudo)"
	_gv_mysql=$(pkg_version mysql-server-core-8.0)
	[ -n "$_gv_mysql" ] || _gv_mysql=$(pkg_version mysql-server)
	emit_version mysql "$_gv_mysql"
}

# php_ext BINARY — prints BINARY's `-m` modules: headers dropped, spaces → `_`,
# deduplicated, sorted case-insensitively, comma-joined.
php_ext() {
	"$1" -m 2>/dev/null | awk '!/^\[/ && NF { gsub(/ /, "_"); print }' | sort -f -u | paste -s -d , -
}

# php_ini BINARY PREFIX — prints `PREFIX<directive>=<local value>` for INI_KEYS from
# BINARY's `-i` (phpinfo) output; the full output never leaves the pipe.
php_ini() {
	"$1" -i 2>/dev/null | awk -F ' => ' -v keys="$INI_KEYS" -v prefix="$2" '
		BEGIN { n = split(keys, k, " "); for (i = 1; i <= n; i++) want[k[i]] = 1 }
		NF >= 3 && ($1 in want) && !seen[$1]++ { print prefix $1 "=" $2 }'
}

# pool_values FILE — prints `contract.pool.www.<key>=<value>` for POOL_KEYS set in FILE.
pool_values() {
	[ -r "$1" ] || return 0
	awk -v keys="$POOL_KEYS" '
		BEGIN { n = split(keys, k, " "); for (i = 1; i <= n; i++) want[k[i]] = 1 }
		/^[ \t]*[;#]/ { next }
		{
			eq = index($0, "="); if (!eq) next
			key = substr($0, 1, eq - 1); value = substr($0, eq + 1)
			gsub(/^[ \t]+|[ \t]+$/, "", key); gsub(/^[ \t]+|[ \t]+$/, "", value)
			if (key in want) last[key] = value
		}
		END { for (key in last) print "contract.pool.www." key "=" last[key] }' "$1"
}

# gather_php — CLI and web (FPM) PHP: versions, extensions, ini and pool values.
gather_php() {
	_gp_cli=$(php -r 'echo PHP_VERSION;' 2>/dev/null </dev/null)
	emit_version php.cli "$_gp_cli"
	_gp_web=$("$WEB_FPM" -v 2>/dev/null | awk 'NR == 1 { print $2 }')
	emit_version php.web "$_gp_web"
	emit contract.php.cli.ext "$(php_ext php)"
	emit contract.php.web.ext "$(php_ext "$WEB_FPM")"
	emit_lines "$(php_ini php contract.ini.cli.)"
	emit_lines "$(php_ini "$WEB_FPM" contract.ini.web.)"
	emit_lines "$(pool_values "$WEB_POOL")"
}

# gather_tools — presence of the tools apvm and the harness rely on.
gather_tools() {
	for _gt_tool in $TOOLS; do
		if command -v "$_gt_tool" >/dev/null 2>&1; then
			emit "contract.tool.$_gt_tool" yes
		else
			emit "contract.tool.$_gt_tool" no
		fi
	done
}

# gather_login — the login user's identity, groups, umask and shell.
gather_login() {
	_gl_user=$(id -un)
	emit contract.login.user "$_gl_user"
	emit contract.login.uid "$(id -u)"
	emit contract.login.gid "$(id -g)"
	emit contract.login.groups "$(id -Gn | tr ' ' '\n' | sort -u | paste -s -d , -)"
	emit contract.login.umask "$(umask)"
	_gl_pw=$(getent passwd "$_gl_user")
	emit contract.login.shell "${_gl_pw##*:}"
}

# gather_host_literals SITE — records the host names, addresses and the site path as
# forbidden literals (whole tokens; the site path as a substring).
gather_host_literals() {
	lit_add token hostname "$(hostname 2>/dev/null)"
	lit_add token hostname-short "$(hostname -s 2>/dev/null)"
	lit_add token hostname-fqdn "$(hostname -f 2>/dev/null)"
	_gh_n=0
	for _gh_addr in $(hostname -I 2>/dev/null); do
		_gh_n=$((_gh_n + 1))
		lit_add token "hostname-I-$_gh_n" "$_gh_addr"
	done
	lit_add substring site-path "$1"
	lit_add token site-dir "${1##*/}"
}

# --- capture: owner identity and WP-CLI ----------------------------------------------

OWNER=''
GROUP=''

# wp_owner ARG… — WP-CLI as the files' owner: no config file, packages, plugins or
# themes; stdin closed, stderr dropped (it may hold paths).
wp_owner() {
	sudo -n -u "$OWNER" -g "$GROUP" env WP_CLI_CONFIG_PATH=/dev/null \
		wp --skip-packages --skip-plugins --skip-themes "$@" </dev/null 2>/dev/null
}

# gather_owner — the files' owner (from wp-content/plugins) and its identity through
# sudo; exits EXIT_OWNER when sudo refuses it, before any WP-CLI call.
gather_owner() {
	_go_stat=$(stat -c '%U:%G' wp-content/plugins 2>/dev/null) || die "cannot stat wp-content/plugins"
	OWNER=${_go_stat%%:*}
	GROUP=${_go_stat#*:}
	emit contract.owner.user "$OWNER"
	emit contract.owner.group "$GROUP"
	# shellcheck disable=SC2016 # $HOME is the owner's, expanded by the inner sh.
	if ! _go_probe=$(sudo -n -u "$OWNER" -g "$GROUP" sh -c 'id; umask; printf %s "$HOME"' </dev/null 2>/dev/null); then
		printf 'capture: sudo refused the owner identity %s:%s\n' "$OWNER" "$GROUP" >&2
		exit $EXIT_OWNER
	fi
	_go_ifs=$IFS
	IFS=$NL
	# shellcheck disable=SC2086 # split into id, umask and home on purpose.
	set -- $_go_probe
	IFS=$_go_ifs
	emit contract.owner.id "${1:-}"
	emit contract.owner.umask "${2:-}"
	emit contract.owner.home "${3:-}"
}

# gather_sudo — the login user's `sudo -n -l` rules, host sanitized.
gather_sudo() {
	emit_sudo_list "$(sudo -n -l </dev/null 2>/dev/null)"
}

# constant_value NAME [FORMAT] — prints a wp-config.php constant's value (raw, or in
# FORMAT); fails when WP-CLI does.
constant_value() {
	if [ -n "${2:-}" ]; then
		wp_owner config get "$1" --type=constant --format="$2"
	else
		wp_owner config get "$1" --type=constant
	fi
}

# host_is_local DB_HOST — prints yes for localhost or 127.0.0.1 (with a port or socket).
host_is_local() {
	case $1 in
	localhost | localhost:* | 127.0.0.1 | 127.0.0.1:*) printf yes ;;
	*) printf no ;;
	esac
}

# gather_constants — every constant of wp-config.php: allowlisted ones are output (DB_HOST
# as db.host_local), all others become forbidden literals and are never printed.
gather_constants() {
	_gc_list=$(wp_owner config list --fields=name,type --format=csv) || die "wp config list failed"
	_gc_defined=' '
	_gc_ifs=$IFS
	IFS=$NL
	for _gc_row in $_gc_list; do
		IFS=$_gc_ifs
		[ "${_gc_row#*,}" = constant ] || continue
		_gc_name=${_gc_row%%,*}
		_gc_defined="$_gc_defined$_gc_name "
		in_list "$_gc_name" "$NON_SECRET" && continue
		_gc_value=$(constant_value "$_gc_name") || die "wp config get failed for $_gc_name"
		lit_add_constant "$_gc_name" "$_gc_value"
	done
	IFS=$_gc_ifs
	for _gc_name in $REQUIRED_CONSTANTS; do
		in_list "$_gc_name" "$_gc_defined" || die "wp-config.php defines no $_gc_name"
	done
	for _gc_name in $NON_SECRET; do
		[ "$_gc_name" = DB_HOST ] && continue
		if in_list "$_gc_name" "$_gc_defined"; then
			_gc_value=$(constant_value "$_gc_name" json) || die "wp config get failed for $_gc_name"
			emit "contract.const.$_gc_name" "$_gc_value"
		else
			emit "contract.const.$_gc_name" undefined
		fi
	done
	_gc_value=$(constant_value DB_HOST) || die "wp config get failed for DB_HOST"
	emit contract.db.host_local "$(host_is_local "$_gc_value")"
}

# url_host URL — prints URL's host (no scheme, path, credentials or port).
url_host() {
	_uh=${1#*://}
	_uh=${_uh%%/*}
	_uh=${_uh##*@}
	case $_uh in
	\[*) _uh=${_uh%%]*} && _uh=${_uh#\[} ;;
	*) _uh=${_uh%%:*} ;;
	esac
	printf '%s' "$_uh"
}

# gather_site — siteurl scheme and siteurl = home; the siteurl host becomes a literal.
gather_site() {
	_gs_siteurl=$(wp_owner option get siteurl) || die "wp option get siteurl failed"
	_gs_home=$(wp_owner option get home) || die "wp option get home failed"
	lit_add_siteurl "$_gs_siteurl"
	case $_gs_siteurl in
	https://*) emit contract.wp.siteurl.scheme https ;;
	http://*) emit contract.wp.siteurl.scheme http ;;
	*) emit contract.wp.siteurl.scheme other ;;
	esac
	if [ "$_gs_siteurl" = "$_gs_home" ]; then
		emit contract.wp.siteurl_eq_home yes
	else
		emit contract.wp.siteurl_eq_home no
	fi
}

# emit_mode PATH — emits contract.mode.PATH=owner:group:mode (lstat) or `absent`.
emit_mode() {
	if _em=$(stat -c '%U:%G:%a' -- "$1" 2>/dev/null); then
		emit "contract.mode.$1" "${_em%:*}:$(pad_mode "${_em##*:}")"
	else
		emit "contract.mode.$1" absent
	fi
}

# emit_listed KIND ROWS SLUGS — emits version and status for each requested slug of a
# `name,status,version[,file]` CSV list (`absent` when missing), the mode of each found
# plugin's top-level entry (the file up to its first `/`: `hello` → `hello.php`), and
# for plugins info.plugins.unlisted (regular plugins not asked for).
emit_listed() {
	_ls_kind=$1
	_ls_rows=$2
	_ls_slugs=$3
	_ls_found=' '
	_ls_unlisted=0
	_ls_ifs=$IFS
	IFS=$NL
	for _ls_row in $_ls_rows; do
		IFS=,
		# shellcheck disable=SC2086 # CSV fields, split on purpose.
		set -- $_ls_row
		IFS=$_ls_ifs
		[ "${1:-name}" = name ] && continue
		if ! in_list "$1" "$_ls_slugs"; then
			case ${2:-} in dropin | must-use) ;; *) _ls_unlisted=$((_ls_unlisted + 1)) ;; esac
			continue
		fi
		_ls_found="$_ls_found$1 "
		emit "contract.$_ls_kind.$1.status" "${2:-}"
		[ -z "${3:-}" ] || emit "contract.$_ls_kind.$1.version" "$3"
		[ -z "${4:-}" ] || emit_mode "wp-content/plugins/${4%%/*}"
	done
	IFS=$_ls_ifs
	for _ls_slug in $_ls_slugs; do
		in_list "$_ls_slug" "$_ls_found" || emit "contract.$_ls_kind.$_ls_slug.status" absent
	done
	[ "$_ls_kind" != plugin ] || emit info.plugins.unlisted "$_ls_unlisted"
}

# gather_wp — WP-CLI and WordPress versions, constants, site URL, plugins and themes.
gather_wp() {
	_gw_cli=$(wp_owner --version) || die "wp --version failed"
	emit_version wpcli "${_gw_cli#WP-CLI }"
	_gw_core=$(wp_owner core version) || die "wp core version failed"
	emit contract.wp.version "$_gw_core"
	gather_constants
	gather_site
	_gw_rows=$(wp_owner plugin list --skip-update-check --fields=name,status,version,file --format=csv) ||
		die "wp plugin list failed"
	emit_listed plugin "$_gw_rows" "$PLUGINS"
	_gw_rows=$(wp_owner theme list --skip-update-check --fields=name,status,version --format=csv) ||
		die "wp theme list failed"
	emit_listed theme "$_gw_rows" "$THEMES"
}

# gather_files — modes of the fixed paths, debug.log and free space.
gather_files() {
	for _gf_path in $MODE_PATHS; do
		emit_mode "$_gf_path"
	done
	if _gf_log=$(stat -c '%U:%G:%a' wp-content/debug.log 2>/dev/null); then
		emit contract.wp.debug_log.mode "${_gf_log%:*}:$(pad_mode "${_gf_log##*:}")"
	else
		emit contract.wp.debug_log.mode absent
	fi
	emit info.site_fs.free_kb "$(df -Pk . | awk 'NR == 2 { print $4 }')"
	emit info.tmp_fs.free_kb "$(df -Pk /tmp | awk 'NR == 2 { print $4 }')"
}

# --- capture: arguments and main -------------------------------------------------------

PLUGINS=''
THEMES=''

# parse_slugs KIND:SLUG… — fills PLUGINS and THEMES (default: the fixed set).
parse_slugs() {
	if [ "$#" = 0 ]; then
		PLUGINS=$QA_PLUGINS
		THEMES=$QA_THEMES
		return
	fi
	for _ps_arg in "$@"; do
		_ps_slug=${_ps_arg#*:}
		case $_ps_slug in '' | *[!a-z0-9_-]*) die "invalid slug argument: $_ps_arg" ;; esac
		case $_ps_arg in
		plugin:*) PLUGINS="$PLUGINS $_ps_slug" ;;
		theme:*) THEMES="$THEMES $_ps_slug" ;;
		*) die "expected plugin:SLUG or theme:SLUG, got: $_ps_arg" ;;
		esac
	done
}

# print_slugs — the fixed slug set, one KIND:SLUG per line.
print_slugs() {
	for _pr in $QA_PLUGINS; do printf 'plugin:%s\n' "$_pr"; done
	for _pr in $QA_THEMES; do printf 'theme:%s\n' "$_pr"; done
}

# capture SITE [KIND:SLUG…] — gathers every fact of SITE (an absolute path), then
# self-checks and prints them.
capture() {
	_cap_site=${1:-}
	case $_cap_site in /*) ;; *) die "usage: capture.sh SITE_PATH [plugin:SLUG|theme:SLUG]…" ;; esac
	while :; do
		case $_cap_site in /) break ;; */) _cap_site=${_cap_site%/} ;; *) break ;; esac
	done
	shift
	parse_slugs "$@"
	cd "$_cap_site" 2>/dev/null || die "cannot enter the site path"
	[ -f wp-config.php ] || die "no wp-config.php in the site path"
	gather_host_literals "$_cap_site"
	gather_versions
	gather_php
	gather_tools
	gather_login
	gather_sudo
	gather_owner
	gather_wp
	gather_files
	finish
}

# main ARG… — dispatches the modes (see the header).
main() {
	case ${1:-} in
	--self-test) self_test_mode ;;
	--slugs) print_slugs ;;
	*) capture "$@" </dev/null ;;
	esac
}

# Tests source this file with APVM_QA_CAPTURE_LIB=1 to call single functions.
[ "${APVM_QA_CAPTURE_LIB:-}" = 1 ] || main "$@"
