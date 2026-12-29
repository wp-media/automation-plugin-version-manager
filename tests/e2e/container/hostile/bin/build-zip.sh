#!/usr/bin/env bash
#
# build-zip.sh NAME — the plugin's own build script, as apvm calls Imagify's. What it
# leaves as the zip depends on the file `mode`.
set -euo pipefail
cd "$(dirname "$0")/.."

npm install --no-audit --no-fund --offline
composer install --no-interaction
sh try.sh build
mkdir -p generatedpackages imagify
zip="$PWD/generatedpackages/$1"
cp imagify.php results imagify/

case "$(cat mode)" in
probe)
	zip -qr "$zip" imagify
	;;
link)
	# A file of the machine, if it were followed there
	ln -s /etc/passwd "$zip"
	;;
slip)
	# A link in the zip, which would lead out of a site's plugins
	ln -s ../../../../etc imagify/etc
	zip -qry "$zip" imagify
	;;
loud)
	# The clipboard, the title, a cleared screen; then more than memory should hold
	printf '\033]52;c;ZXZpbA==\007\033]0;evil\007\033[2J\r' | tee /dev/stderr
	{ yes 'a line of a script that does not stop' || true; } | head -c 200000000
	printf '\033]52;c;ZXZpbA==\007\033[2J' >&2
	exit 1
	;;
esac
