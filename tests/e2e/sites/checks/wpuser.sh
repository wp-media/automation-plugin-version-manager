# shellcheck shell=bash
# The remote shell, not this one, expands the $… inside single-quoted command lines.
# shellcheck disable=SC2016
#
# Group `wpuser` — plan §3.6 "WordPress user facts" (P4.5 Step 0): how WP-CLI 2.12.0's
# `--user` resolves and fails, and what eligibility can read under DISALLOW_FILE_MODS and on
# multisite. Every harness site's installer is `admin` (ID 1). Checks that change a site
# reset it first.

# The two read flags apvm's step W runs with.
WPUSER_SKIP=(--skip-plugins --skip-themes)

# check_wpuser_current — `--user=1` makes user 1 the current user inside `wp eval`.
check_wpuser_current() {
	wp_run single eval 'echo get_current_user_id();' --user=1 "${WPUSER_SKIP[@]}"
	note_run "wp --user=1 eval get_current_user_id"
	expect_eq "exit, stdout, stderr" "$RUN_RC|$RUN_OUT|$RUN_ERR" "0|1|"
}

# check_wpuser_unknown — an unknown user ends the command with WP-CLI's error and exit 1.
check_wpuser_unknown() {
	local ok=0
	wp_run single eval 'echo get_current_user_id();' --user=nosuchuser "${WPUSER_SKIP[@]}"
	note_run "wp --user=nosuchuser eval"
	expect_eq "exit" "$RUN_RC" 1 || ok=1
	expect_eq "stdout" "$RUN_OUT" "" || ok=1
	expect_eq "stderr" "$RUN_ERR" "Error: Invalid user ID, email or login: 'nosuchuser'" || ok=1
	return $ok
}

# check_wpuser_ambiguous — a login made of digits that is also an ID: the ID wins, and the
# warning goes to stderr only (stdout carries the payload alone).
check_wpuser_ambiguous() {
	local ok=0
	reset_sites single
	wp_run single user create 1 one@example.com --role=subscriber --porcelain "${WPUSER_SKIP[@]}" || {
		note_run "wp user create 1"
		return 1
	}
	note "user with login '1' created: ID $RUN_OUT"
	wp_run single eval 'echo get_current_user_id();' --user=1 "${WPUSER_SKIP[@]}"
	note_run "wp --user=1 eval (login '1' exists too)"
	expect_eq "exit" "$RUN_RC" 0 || ok=1
	expect_eq "stdout (the ID wins)" "$RUN_OUT" 1 || ok=1
	expect_match "stderr" "$RUN_ERR" '^Warning: Ambiguous user match' || ok=1
	reset_sites single
	return $ok
}

# check_wpuser_file_mods — under DISALLOW_FILE_MODS the admin's `allcaps` still grants the
# plugin capabilities, while `user_can()` (map_meta_cap) refuses install and delete.
check_wpuser_file_mods() {
	local ok=0 code
	code='$u = wp_get_current_user(); $r = array(); foreach ( array( "activate_plugins", "install_plugins", "delete_plugins" ) as $c ) { $r[] = $c . "=" . ( empty( $u->allcaps[ $c ] ) ? 0 : 1 ) . "/" . ( user_can( $u, $c ) ? 1 : 0 ); } echo implode( " ", $r );'
	reset_sites single
	wp_run single eval "$code" --user=1 "${WPUSER_SKIP[@]}"
	expect_eq "without the constant (allcaps/user_can)" "$RUN_OUT" \
		"activate_plugins=1/1 install_plugins=1/1 delete_plugins=1/1" || ok=1
	wp_run single config set DISALLOW_FILE_MODS true --raw --type=constant || {
		note_run "wp config set DISALLOW_FILE_MODS"
		return 1
	}
	wp_run single eval "$code" --user=1 "${WPUSER_SKIP[@]}"
	note_run "with DISALLOW_FILE_MODS"
	expect_eq "with DISALLOW_FILE_MODS (allcaps/user_can)" "$RUN_OUT" \
		"activate_plugins=1/1 install_plugins=1/0 delete_plugins=1/0" || ok=1
	reset_sites single
	return $ok
}

# WPUSER_MS_PICK — the snippet's multisite pick: the lowest-ID user whose exact login
# get_super_admins() lists (get_user_by() alone matches any case).
WPUSER_MS_PICK='$a = get_super_admins(); $p = null; foreach ( $a as $l ) { $u = get_user_by( "login", $l ); if ( $u && in_array( $u->user_login, $a, true ) && ( null === $p || $u->ID < $p->ID ) ) { $p = $u; } } echo $p ? $p->ID . " " . $p->user_login : "none";'

# check_wpuser_multisite_pick — on multisite the pick is the lowest-ID super admin
# (get_super_admins(): logins), here the installer; a site administrator is not one, and on
# multisite user_can() refuses install_plugins to anyone but a super admin.
check_wpuser_multisite_pick() {
	local ok=0 pick=$WPUSER_MS_PICK
	reset_sites multi
	wp_run multi eval 'echo implode( ",", get_super_admins() );' "${WPUSER_SKIP[@]}"
	expect_eq "get_super_admins()" "$RUN_OUT" admin || ok=1
	wp_run multi eval "$pick" "${WPUSER_SKIP[@]}"
	note_run "pick"
	expect_eq "pick (ID login)" "$RUN_OUT" "1 admin" || ok=1
	wp_run multi user create siteadmin siteadmin@example.com --role=administrator --porcelain "${WPUSER_SKIP[@]}" || {
		note_run "wp user create siteadmin"
		return 1
	}
	wp_run multi eval '$u = wp_get_current_user(); echo ( is_super_admin() ? 1 : 0 ) . " " . ( empty( $u->allcaps["install_plugins"] ) ? 0 : 1 ) . "/" . ( user_can( $u, "install_plugins" ) ? 1 : 0 );' \
		--user=siteadmin "${WPUSER_SKIP[@]}"
	note_run "site administrator"
	expect_eq "site administrator: super admin, install_plugins (allcaps/user_can)" "$RUN_OUT" "0 1/0" || ok=1
	wp_run multi eval "$pick" "${WPUSER_SKIP[@]}"
	expect_eq "pick unchanged by a site administrator" "$RUN_OUT" "1 admin" || ok=1
	reset_sites multi
	return $ok
}

# check_wpuser_multisite_case — `site_admins` listing `ADMIN` for the user `admin`:
# get_user_by() finds it (the column's collation ignores case), is_super_admin() does not (an
# exact in_array), so the pick skips it.
check_wpuser_multisite_case() {
	local ok=0
	reset_sites multi
	wp_run multi eval 'update_site_option( "site_admins", array( "ADMIN" ) );' "${WPUSER_SKIP[@]}" || {
		note_run "update_site_option site_admins"
		return 1
	}
	wp_run multi eval 'echo get_user_by( "login", "ADMIN" )->ID . " " . ( is_super_admin( 1 ) ? 1 : 0 );' "${WPUSER_SKIP[@]}"
	note_run "get_user_by ADMIN, is_super_admin(1)"
	expect_eq "get_user_by('login', 'ADMIN') ID, is_super_admin(1)" "$RUN_OUT" "1 0" || ok=1
	wp_run multi eval "$WPUSER_MS_PICK" "${WPUSER_SKIP[@]}"
	expect_eq "pick" "$RUN_OUT" none || ok=1
	reset_sites multi
	return $ok
}

# check_wpuser_skip_flags — `--user` applies with and without --skip-plugins --skip-themes
# (it is set on `init`, which runs either way).
check_wpuser_skip_flags() {
	local ok=0
	wp_run single eval 'echo get_current_user_id();' --user=admin "${WPUSER_SKIP[@]}"
	expect_eq "with --skip-plugins --skip-themes: exit, stdout" "$RUN_RC|$RUN_OUT" "0|1" || ok=1
	wp_run single eval 'echo get_current_user_id();' --user=admin
	expect_eq "without them: exit, stdout" "$RUN_RC|$RUN_OUT" "0|1" || ok=1
	wp_run single eval 'echo get_current_user_id();' "${WPUSER_SKIP[@]}"
	expect_eq "no --user: exit, stdout" "$RUN_RC|$RUN_OUT" "0|0" || ok=1
	return $ok
}

group_wpuser() {
	check wpuser.current "--user=1: user 1 is the current user" check_wpuser_current
	check wpuser.unknown "An unknown --user: WP-CLI's error, exit 1" check_wpuser_unknown
	check wpuser.ambiguous "A numeric login equal to an ID: the ID wins, warning on stderr" check_wpuser_ambiguous
	check wpuser.file-mods "DISALLOW_FILE_MODS: allcaps grants, user_can refuses" check_wpuser_file_mods
	check wpuser.multisite-pick "Multisite: the pick is the lowest-ID super admin" check_wpuser_multisite_pick
	check wpuser.multisite-case "Multisite: a super admin listed in another case is not picked" check_wpuser_multisite_case
	check wpuser.skip-flags "--user works with --skip-plugins --skip-themes" check_wpuser_skip_flags
}
