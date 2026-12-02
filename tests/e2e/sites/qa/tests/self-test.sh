#!/bin/sh
# shellcheck shell=sh
#
# self-test.sh — fixtures for capture.sh's self-check (plan P13.2) and unit tests of its
# pure helpers, plus offline tests of the pinned downloads (pins.sh). Fixtures run under
# every shell found among sh, dash and bash; the unit tests run in the shell that runs
# this file (CI: /bin/sh). Every value below is fake.
# Exit 0 when all pass, 1 otherwise; prints one line per failure and a summary.

set -u

HERE=$(CDPATH='' cd -- "$(dirname -- "$0")" >/dev/null && pwd) || exit 1
CAPTURE="$HERE/../capture.sh"
WORK=$(mktemp -d) || exit 1
trap 'rm -rf "$WORK"' EXIT
trap 'exit 1' INT TERM

PASSED=0
FAILED=0
NL='
'
CTL_A=$(printf '\001')
CTL_DEL=$(printf '\177')

# pass — counts a passed assertion.
pass() { PASSED=$((PASSED + 1)); }

# fail DESC REASON — counts and prints a failed assertion.
fail() {
	FAILED=$((FAILED + 1))
	printf 'FAIL: %s: %s\n' "$1" "$2"
}

# run_fixture SHELL LINE… — runs `capture.sh --self-test` under SHELL with the LINEs
# as the fixture (a file, not a pipe: counters must stay in this shell); sets R_RC,
# R_OUT and R_ERR.
run_fixture() {
	_sh=$1
	shift
	printf '%s\n' "$@" >"$WORK/fixture"
	"$_sh" "$CAPTURE" --self-test <"$WORK/fixture" >"$WORK/out" 2>"$WORK/err"
	R_RC=$?
	R_OUT=$(cat "$WORK/out")
	R_ERR=$(cat "$WORK/err")
}

# expect_fail SHELL DESC WANT SECRET LINE… — the fixture LINEs must fail the self-check
# (exit 3, empty stdout) with WANT (`<check> in key <key>`) on stderr and never SECRET.
expect_fail() {
	_d="[$1] $2"
	_want=$3
	_secret=$4
	_sh=$1
	shift 4
	run_fixture "$_sh" "$@"
	[ "$R_RC" = 3 ] || {
		fail "$_d" "exit $R_RC, want 3"
		return
	}
	[ -z "$R_OUT" ] || {
		fail "$_d" "stdout not empty"
		return
	}
	case $R_ERR in *"self-check: $_want"*) ;; *)
		fail "$_d" "stderr lacks '$_want': $R_ERR"
		return
		;;
	esac
	case $R_ERR in *"$_secret"*)
		fail "$_d" "stderr shows the value"
		return
		;;
	esac
	pass
}

# expect_pass SHELL DESC WANT LINE… — the fixture LINEs must pass (exit 0, empty
# stderr) and print exactly WANT (the sorted output lines).
expect_pass() {
	_d="[$1] $2"
	_want=$3
	_sh=$1
	shift 3
	run_fixture "$_sh" "$@"
	[ "$R_RC" = 0 ] || {
		fail "$_d" "exit $R_RC, want 0: $R_ERR"
		return
	}
	[ -z "$R_ERR" ] || {
		fail "$_d" "stderr: $R_ERR"
		return
	}
	[ "$R_OUT" = "$_want" ] || {
		fail "$_d" "stdout differs: $R_OUT"
		return
	}
	pass
}

# Real §3.7-shaped lines that must never trip the check.
SECURE_PATH='contract.sudo.defaults.1=env_reset, mail_badpass, secure_path=/usr/local/sbin\:/usr/local/bin\:/usr/sbin\:/usr/bin\:/sbin\:/bin\:/snap/bin, use_pty'
NEGATIVES="contract.const.FS_METHOD=\"direct\"
contract.ini.web.opcache.interned_strings_buffer=8
contract.mode.wp-content=www-data:www-data:0777
contract.php.web.ext=bcmath,calendar,Core,ctype,curl,igbinary,imagick,Zend_OPcache
contract.php.web.version=8.5
contract.plugin.wordpress-beta-tester.version=4.0.1
contract.plugin.x.version=4.3.4.1
contract.sudo.rule=(ALL : ALL) ALL
contract.tool.wp=yes
contract.wp.version=7.2-RC3
contract.x=*
info.mysql.version=8.0.99-0ubuntu0.24.04.9
$SECURE_PATH"

# positives SHELL — every fixture that must fail, one check each.
positives() {
	s=$1
	expect_fail "$s" ipv4 'pattern ipv4 in key contract.x' '10.0.0.1' 'contract.x=10.0.0.1'
	expect_fail "$s" 'ipv6 short' 'pattern ipv6-short in key contract.x' 'fe80' 'contract.x=fe80::1'
	expect_fail "$s" 'ipv6 full' 'pattern ipv6 in key contract.x' '2001' 'contract.x=2001:db8:0:0:0:0:0:1'
	expect_fail "$s" '40-char token' 'pattern token in key contract.x' 'Ab3dEf' \
		'contract.x=Ab3dEf6hIj9lMn2pQr5tUv8xYz1bCd4fGh7jK0mN'
	expect_fail "$s" email 'pattern email in key contract.x' 'a@b' 'contract.x=a@b.example'
	expect_fail "$s" 'version outside a .version key' 'pattern ipv4 in key contract.plugin.x' '4.3.4.1' \
		'contract.plugin.x=4.3.4.1,active'
	expect_fail "$s" 'version not starting with a digit' 'version format in key info.x.version' '=abc' \
		'info.x.version=abc'
	expect_fail "$s" 'version with ::' 'version format in key info.x.version' '1::2' 'info.x.version=1::2'
	expect_fail "$s" 'version with a 20-alnum run' 'version format in key info.x.version' 'Ab3dEf' \
		'info.x.version=1.0-Ab3dEf6hIj9lMn2pQr5t'
	expect_fail "$s" 'version over 64 chars' 'version format in key info.x.version' '.1.1.1.1' \
		"info.x.version=1$(printf '.1%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32)"
	expect_fail "$s" 'hostname as a token' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' 'contract.x=served by qa-box-7 today'
	expect_fail "$s" 'address inside a .version line' 'literal hostname-I-1 in key info.x.version' '192.0.2.10' \
		'@token hostname-I-1 192.0.2.10' 'info.x.version=192.0.2.10'
	expect_fail "$s" 'IPv6 address becomes a substring' 'literal hostname-I-2 in key contract.x' 'db8::5' \
		'@token hostname-I-2 2001:db8::5' 'contract.x=at 2001:db8::5'
	expect_fail "$s" 'DB_PASSWORD inside a value' 'literal DB_PASSWORD in key contract.x' 'Zq7pWk' \
		'@const DB_PASSWORD Zq7pWk' 'contract.x=abcZq7pWkdef'
	expect_fail "$s" 'DB_PASSWORD starting with -' 'literal DB_PASSWORD in key contract.x' 'xPw9' \
		'@const DB_PASSWORD -xPw9' 'contract.x=v-xPw9'
	expect_fail "$s" 'unlisted constant value' 'literal SOME_LICENSE_KEY in key contract.x' '9Kd2' \
		'@const SOME_LICENSE_KEY lic-9Kd2' 'contract.x=lic-9Kd2'
	expect_fail "$s" 'site path' 'literal site-path in key contract.x' 'site.test' \
		'@substr site-path /srv/fake/site.test' 'contract.x=/srv/fake/site.test/wp-content'
	expect_fail "$s" 'literal inside the key is withheld' 'literal hostname-fqdn in key <withheld>' 'example' \
		'@token hostname-fqdn qa.example.test' 'contract.mode.qa.example.test=1'
	expect_fail "$s" 'host in a quoted value' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' 'contract.x="qa-box-7"'
	expect_fail "$s" 'host after @' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' 'contract.x=root@qa-box-7'
	expect_fail "$s" 'host before a suffix' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' 'contract.x=/run/qa-box-7.sock'
	expect_fail "$s" 'siteurl host before -error.log' 'literal siteurl-host in key contract.x' 'example' \
		'@siteurl https://bwu.example.test/' 'contract.x=bwu.example.test-error.log'
	expect_fail "$s" 'siteurl host before .sock' 'literal siteurl-host in key contract.x' 'example' \
		'@siteurl https://bwu.example.test/' 'contract.x=/run/bwu.example.test.sock'
	expect_fail "$s" 'sibling vhost' 'literal siteurl-domain in key contract.x' 'example' \
		'@siteurl https://bwu.example.test/' 'contract.x=other.example.test'
	expect_fail "$s" 'site directory with dots' 'literal site-dir in key contract.x' 'example' \
		'@token site-dir bwu.example.test' 'contract.x=bwu.example.test:443'
	expect_fail "$s" 'host in a sudo rule' 'literal hostname in key contract.sudo.rule.1' 'qa-box-7' \
		'@token hostname qa-box-7' '@sudo User ubuntu may run the following commands on qa-box-7:' \
		'@sudo     (ALL) NOPASSWD: /usr/bin/ssh qa-box-7'
	expect_fail "$s" 'host before -fpm.sock' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' 'contract.x=/run/php/qa-box-7-fpm.sock'
	expect_fail "$s" 'host after a dash' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' 'contract.x=php-qa-box-7'
	expect_fail "$s" 'host between dashes' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' 'contract.x=x-qa-box-7-y'
	expect_fail "$s" 'host after \001' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' "contract.x=a${CTL_A}qa-box-7"
	expect_fail "$s" 'host before \177' 'literal hostname in key contract.x' 'qa-box-7' \
		'@token hostname qa-box-7' "contract.x=qa-box-7${CTL_DEL}b"
}

# expect_error SHELL DESC LINE… — the fixture LINEs are refused as input (exit 1, empty
# stdout).
expect_error() {
	_d="[$1] $2"
	_sh=$1
	shift 2
	run_fixture "$_sh" "$@"
	if [ "$R_RC" = 1 ] && [ -z "$R_OUT" ]; then pass; else fail "$_d" "exit $R_RC, want 1"; fi
}

# negatives SHELL — fixtures that must pass, alone and all together.
negatives() {
	s=$1
	_ifs=$IFS
	IFS=$NL
	for _line in $NEGATIVES; do
		IFS=$_ifs
		expect_pass "$s" "negative: $_line" "$_line" "$_line"
	done
	IFS=$_ifs
	_sorted=$(printf '%s\n' "$NEGATIVES" | LC_ALL=C sort -u)
	expect_pass "$s" 'all negatives with literals' "$_sorted" '@token hostname' '@const DB_PASSWORD' \
		'@token DB_USER wp' '@const SECRET_KEY abc' '@const FS_METHOD direct' \
		'@siteurl https://bwu.example.test/' '@token hostname ip-10-0-0-5' "$NEGATIVES"
	expect_pass "$s" 'a short DB_USER: only whole tokens and dash-joined parts count' \
		'contract.x=wpa-b,a_wp,wpwp,xwp-a' '@token DB_USER wp' 'contract.x=wpa-b,a_wp,wpwp,xwp-a'
	expect_pass "$s" 'DB_USER via the constant path stays a whole token' \
		'contract.plugin.wordpress-beta-tester.version=4.0.1' \
		'@const DB_USER wp' 'contract.plugin.wordpress-beta-tester.version=4.0.1'
	expect_pass "$s" 'sudo headers are sanitized' "contract.sudo.defaults.1=env_reset, use_pty
contract.sudo.header.defaults=Matching Defaults entries for ubuntu on <host>:
contract.sudo.header.rules=User ubuntu may run the following commands on <host>:
contract.sudo.rule.1=(ALL : ALL) ALL
contract.sudo.rule.2=(ALL) NOPASSWD: ALL" \
		'@token hostname qa-box-7' '@sudo Matching Defaults entries for ubuntu on qa-box-7:' \
		'@sudo     env_reset, use_pty' '@sudo User ubuntu may run the following commands on qa-box-7:' \
		'@sudo     (ALL : ALL) ALL' '@sudo     (ALL) NOPASSWD: ALL'
}

# eq DESC GOT WANT — asserts GOT = WANT.
eq() {
	if [ "$2" = "$3" ]; then pass; else fail "$1" "got '$2', want '$3'"; fi
}

# truth DESC CMD… — asserts CMD succeeds; falsity — that it fails.
truth() {
	_t=$1
	shift
	if "$@"; then pass; else fail "$_t" 'returned false'; fi
}
falsity() {
	_t=$1
	shift
	if "$@"; then fail "$_t" 'returned true'; else pass; fi
}

# units — the pure helpers of capture.sh, sourced in a subshell (its globals stay there).
units() (
	_p0=$PASSED _f0=$FAILED # the caller adds only this subshell's counts
	APVM_QA_CAPTURE_LIB=1
	# shellcheck source=../capture.sh
	. "$CAPTURE"
	set +f
	eq 'major_minor epoch' "$(major_minor '1:9.9p1-1ubuntu1.1')" 9.9
	eq 'major_minor deb' "$(major_minor '8.0.99-0ubuntu0.24.04.9')" 8.0
	eq 'major_minor os' "$(major_minor 24.04)" 24.04
	eq 'major_minor sudo' "$(major_minor 1.8.99p1-1ubuntu1)" 1.8
	eq 'major_minor no minor' "$(major_minor 7)" ''
	eq 'major_minor text' "$(major_minor abc)" ''
	eq 'major_minor empty' "$(major_minor '')" ''
	eq 'pad_mode 3' "$(pad_mode 777)" 0777
	eq 'pad_mode 4' "$(pad_mode 1777)" 1777
	eq 'pad_mode 1' "$(pad_mode 0)" 0000
	eq 'trim_leading' "$(trim_leading "	  (ALL) ALL ")" '(ALL) ALL '
	eq 'url_host https' "$(url_host https://a.example.test/wp)" a.example.test
	eq 'url_host creds port' "$(url_host http://u:p@h.test:8080/x)" h.test
	eq 'url_host ipv6' "$(url_host 'http://[2001:db8::1]:80/')" 2001:db8::1
	eq 'url_host bare' "$(url_host http://h.test)" h.test
	eq 'host_is_local localhost' "$(host_is_local localhost)" yes
	eq 'host_is_local socket' "$(host_is_local localhost:/run/mysqld/mysqld.sock)" yes
	eq 'host_is_local loopback port' "$(host_is_local 127.0.0.1:3306)" yes
	eq 'host_is_local remote' "$(host_is_local db.test)" no
	eq 'sudo_header defaults' "$(sudo_header 'Matching Defaults entries for u on h.test:')" \
		'Matching Defaults entries for u on <host>:'
	eq 'sudo_header other' "$(sudo_header '    (ALL) ALL')" ''
	truth 'has_separator colon' has_separator 'a:b'
	truth 'has_separator tab' has_separator "a	b"
	truth 'has_separator dot' has_separator 'a.b'
	truth 'has_separator at' has_separator 'a@b'
	falsity 'has_separator word' has_separator 'a-b_C9'
	truth 'SEPS has 188 bytes' [ "$(printf '%s' "$SEPS" | wc -c | tr -d ' ')" = 188 ]
	case $SEPS in *"$CTL_A"* | *"$CTL_DEL"*) fail 'SEPS lacks \001 and \177' 'holds one' ;; *) pass ;; esac
	split_safe "a${CTL_A}b${CTL_DEL}${CTL_A}c"
	eq 'split_safe maps \001 and \177' "$SPLIT_SAFE" 'a b  c'
	split_safe 'a b'
	eq 'split_safe leaves other text' "$SPLIT_SAFE" 'a b'
	truth 'version_ok deb' version_ok '1:9.9p1-1ubuntu1.1'
	_v63=$(printf '.1%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31)
	truth 'version_ok 64 chars' version_ok "1${_v63}2"
	falsity 'version_ok 65 chars' version_ok "1${_v63}23"
	falsity 'version_ok 20-digit run' version_ok "1$(printf '%020d' 0)"
	falsity 'version_ok space' version_ok '1.0 beta'
	falsity 'version_ok empty' version_ok ''
	truth 'in_list hit' in_list b 'a b c'
	falsity 'in_list partial' in_list b 'ab c'
	truth 'line_has_token separator split' line_has_token 'k=a:b/c(d) e' d
	truth 'line_has_token V-*' line_has_token 'k=a-b' a
	truth 'line_has_token *-V' line_has_token 'k=b-a' a
	truth 'line_has_token *-V-*' line_has_token 'k=b-a-c' a
	falsity 'line_has_token inside a word' line_has_token 'k=ba-c' a
	falsity 'line_has_token underscore does not join' line_has_token 'k=a_b' a
	truth 'line_has_token after \001' line_has_token "k=x${CTL_A}a" a
	truth 'line_has_token before \177' line_has_token "k=a${CTL_DEL}x" a
	falsity 'line_has_token no glob' line_has_token 'k=abc' 'a*'
	truth 'line_has_token quoted' line_has_token '"h-1"' h-1
	eq 'report_key no key' "$(report_key 'no-equals')" '<no key>'
	(
		lit_add substring K "one${NL}${NL}two"
		eq 'multi-line literal count' "$LIT_N" 2
		eq 'multi-line literal lines' "$LIT_VALUE_0|$LIT_VALUE_1|$LIT_CLASS_1" 'one|two|substring'
		check_literals 'contract.x=a two b' 2>/dev/null
		eq 'multi-line literal caught' $? 1
	)
	(
		lit_add_siteurl https://a.b.example.test:8443/x
		eq 'siteurl literals' "$LIT_CLASS_0 $LIT_VALUE_0|$LIT_NAME_1 $LIT_VALUE_1" \
			'substring a.b.example.test|siteurl-domain example.test'
	)
	(
		lit_add_siteurl http://10.1.2.3/
		eq 'siteurl IPv4 has no domain' "$LIT_N|$LIT_CLASS_0" '1|substring'
	)
	(
		lit_add_siteurl http://localhost/
		eq 'siteurl single label' "$LIT_N|$LIT_CLASS_0" '1|token'
	)
	check_pattern broken '(' 'k=1' 2>"$WORK/cp-err"
	eq 'check_pattern grep error fails closed' "$?|$(cat "$WORK/cp-err")" \
		'1|capture: self-check: pattern broken could not run'
	(
		emit_sudo_list "    stray before any header
Runas and Command-specific defaults for u:
    Defaults!/bin/x !requiretty"
		eq 'emit_sudo_list cmd_defaults' "$OUT" "contract.sudo.header.cmd_defaults=Runas and Command-specific defaults for u:
contract.sudo.cmd_defaults.1=Defaults!/bin/x !requiretty
"
	)
	# shellcheck disable=SC2016 # $1 belongs to the fake binary.
	printf '%s\n' '#!/bin/sh' 'case $1 in' \
		"-i) printf '%s\\n' 'PHP Version => 8.5.1' 'memory_limit => 256M => 256M' 'memory_limit => 1M => 1M' 'date.timezone => UTC => UTC' 'foo => 1 => 1' ;;" \
		"-m) printf '%s\\n' '[PHP Modules]' zlib Core ctype 'Zend OPcache' '' '[Zend Modules]' 'Zend OPcache' ;;" \
		'esac' >"$WORK/fakephp"
	chmod +x "$WORK/fakephp"
	eq 'php_ini' "$(php_ini "$WORK/fakephp" p.)" 'p.memory_limit=256M
p.date.timezone=UTC'
	eq 'php_ext' "$(php_ext "$WORK/fakephp")" 'Core,ctype,Zend_OPcache,zlib'
	(
		# A fake WP-CLI: config list and config get only.
		wp_owner() {
			case "$1 $2" in
			'config list') printf '%s\n' name,type DB_NAME,constant DB_USER,constant DB_PASSWORD,constant \
				DB_HOST,constant WP_DEBUG,constant AUTH_KEY,constant table_prefix,variable ;;
			'config get')
				case $3 in
				DB_NAME) printf fake_db ;;
				DB_USER) printf wp ;;
				DB_PASSWORD) printf pw-1 ;;
				DB_HOST) printf localhost:/run/mysqld/mysqld.sock ;;
				WP_DEBUG) printf true ;;
				AUTH_KEY) printf 'k1\nk2' ;;
				*) return 1 ;;
				esac
				;;
			*) return 1 ;;
			esac
		}
		gather_constants
		_lits=''
		_n=0
		while [ "$_n" -lt "$LIT_N" ]; do
			eval "_lits=\"\$_lits\$LIT_NAME_$_n:\$LIT_CLASS_$_n:\$LIT_VALUE_$_n \""
			_n=$((_n + 1))
		done
		eq 'gather_constants literals' "$_lits" \
			'DB_NAME:token:fake_db DB_USER:token:wp DB_PASSWORD:substring:pw-1 AUTH_KEY:substring:k1 AUTH_KEY:substring:k2 '
		case $OUT in *'contract.const.WP_DEBUG=true'*'contract.const.WP_CACHE=undefined'*'contract.db.host_local=yes'*) pass ;;
		*) fail 'gather_constants output' "$OUT" ;; esac
		case $OUT in *DB_PASSWORD* | *pw-1* | *k1* | *fake_db*) fail 'gather_constants output' 'a secret name or value' ;; *) pass ;; esac
	)
	(
		wp_owner() {
			case "$1 $2" in
			'config list') printf '%s\n' name,type DB_NAME,constant DB_USER,constant ;;
			*) printf x ;;
			esac
		}
		gather_constants
	) 2>"$WORK/gc-err"
	eq 'gather_constants requires DB_PASSWORD' "$?|$(cat "$WORK/gc-err")" '1|capture: wp-config.php defines no DB_PASSWORD'
	eq 'print_slugs' "$(print_slugs | tr '\n' ' ')" \
		'plugin:akismet plugin:hello plugin:query-monitor plugin:wordpress-beta-tester plugin:transients-manager plugin:wp-rollback plugin:mainwp-child plugin:backwpup-helper theme:twentytwentyfive theme:twentytwentyfour theme:twentytwentythree theme:ipsum '
	(parse_slugs plugin:a theme:b plugin:c && eq 'parse_slugs' "$PLUGINS|$THEMES" ' a c| b')
	(parse_slugs && eq 'parse_slugs default' "$PLUGINS|$THEMES" "$QA_PLUGINS|$QA_THEMES")
	(parse_slugs 'plugin:Bad Slug') 2>/dev/null
	eq 'parse_slugs invalid' $? 1
	(parse_slugs other:a) 2>/dev/null
	eq 'parse_slugs bad kind' $? 1
	(emit k "a${NL}b") 2>/dev/null
	eq 'emit refuses newline' $? 1
	(
		emit_listed plugin "name,status,version,file
hello,active,1.7.2,hello.php
akismet,inactive,5.7.2,akismet/akismet.php
extra,active,1.0,extra/extra.php
db.php,dropin,,db.php" 'hello akismet gone'
		eq 'emit_listed' "$OUT" "contract.plugin.hello.status=active
contract.plugin.hello.version=1.7.2
contract.mode.wp-content/plugins/hello.php=absent
contract.plugin.akismet.status=inactive
contract.plugin.akismet.version=5.7.2
contract.mode.wp-content/plugins/akismet=absent
contract.plugin.gone.status=absent
info.plugins.unlisted=1
"
	)
	printf '%s\n' '; comment' 'user = www-data' ' pm.max_children = 5 ' ';listen.mode = 0600' \
		'listen.mode = 0660' 'php_admin_value[x] = y' >"$WORK/pool.conf"
	eq 'pool_values' "$(pool_values "$WORK/pool.conf" | LC_ALL=C sort)" "contract.pool.www.listen.mode=0660
contract.pool.www.pm.max_children=5
contract.pool.www.user=www-data"
	printf 'PASSED=%s FAILED=%s\n' $((PASSED - _p0)) $((FAILED - _f0)) >"$WORK/units"
)

# baseline — facts.txt holds only sorted, unique contract.* lines that pass the
# self-check and cover every fixed slug; facts.ignore lines are `[if-absent:<fixed
# plugin slug> ]<glob>  # <reason>`.
baseline() {
	_facts="$HERE/../facts.txt"
	_ignore="$HERE/../facts.ignore"
	if [ ! -s "$_facts" ]; then
		fail baseline 'facts.txt missing or empty'
		return
	fi
	if grep -v '^contract\.' "$_facts" >/dev/null; then fail baseline 'a line outside contract.*'; else pass; fi
	if LC_ALL=C sort -u -c "$_facts" 2>/dev/null; then pass; else fail baseline 'facts.txt not sorted and unique'; fi
	if sh "$CAPTURE" --self-test <"$_facts" >/dev/null 2>"$WORK/err"; then
		pass
	else
		fail baseline "facts.txt fails the self-check: $(cat "$WORK/err")"
	fi
	for _slug in $(sh "$CAPTURE" --slugs); do
		_kind=${_slug%%:*}
		if grep -q "^contract\\.$_kind\\.${_slug#*:}\\.status=" "$_facts"; then pass; else fail baseline "no status for $_slug"; fi
	done
	_plugins=$(sh "$CAPTURE" --slugs | sed -n 's/^plugin://p' | tr '\n' ' ')
	while IFS= read -r _line || [ -n "$_line" ]; do
		case $_line in '' | '#'*) continue ;; esac
		case $_line in
		*[!\ ]'  # '?*) ;;
		*)
			fail baseline "facts.ignore line without '  # reason': $_line"
			continue
			;;
		esac
		case $_line in
		if-absent:*)
			_slug=${_line#if-absent:}
			_slug=${_slug%% *}
			case " $_plugins" in *" $_slug "*) pass ;; *) fail baseline "if-absent slug not in the set: $_slug" ;; esac
			;;
		*) pass ;;
		esac
	done <"$_ignore"
}

# shellcheck source=pins.sh
. "$HERE/pins.sh"

SHELLS=''
for _sh in sh dash bash; do
	command -v "$_sh" >/dev/null 2>&1 && SHELLS="$SHELLS $_sh"
done
for _sh in $SHELLS; do
	positives "$_sh"
	negatives "$_sh"
	expect_error "$_sh" 'unknown fixture directive' '@bogus a b' 'contract.x=1'
done
baseline
pins
units
# The subshell's counts come back through a file (it shares no variables).
if [ -r "$WORK/units" ]; then
	_units=$(cat "$WORK/units")
	_up=${_units#PASSED=}
	_up=${_up%% *}
	_uf=${_units##*FAILED=}
	PASSED=$((PASSED + _up))
	FAILED=$((FAILED + _uf))
else
	fail units 'did not finish'
fi

printf 'self-test: %s passed, %s failed (shells:%s)\n' "$PASSED" "$FAILED" "$SHELLS"
[ "$FAILED" = 0 ]
