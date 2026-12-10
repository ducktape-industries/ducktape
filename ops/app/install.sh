#!/usr/bin/env bash
# `make install-app`: installs the desktop app at the commit forge's app `main` names when it runs, the app commit a release's web check builds,
# from a checkout under target/ that this script owns and repairs to that commit, never a tree anyone edits.
set -euo pipefail

die() {
	printf 'app install: %s\n' "$*" >&2
	exit 1
}

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
checkout=${APP_CHECKOUT_DIR:-$repo_root/target/unified-install/ducktape-app}
app_repo=${APP_REPO:-duck://duckpond-725bcad1/forge/app}
app_make=${APP_MAKE:-make}
export CARGO_TARGET_DIR=${APP_CARGO_TARGET_DIR:-$repo_root/target/unified-install/app-target}
export CARGO_BUILD_JOBS

mkdir -p "$(dirname -- "$checkout")"
if [ -e "$checkout" ]; then
	[ -d "$checkout/.git" ] || die "checkout_not_git: refusing to replace $checkout"
else
	git init --quiet "$checkout" || die "init_failed: could not create $checkout"
fi
git -C "$checkout" fetch --quiet --no-tags "$app_repo" refs/heads/main \
	|| die "fetch_failed: could not fetch the App's main from $app_repo"
app_rev=$(git -C "$checkout" rev-parse --verify FETCH_HEAD)
git -C "$checkout" checkout --detach --force --quiet "$app_rev" \
	|| die "checkout_failed: could not select App commit $app_rev"
git -C "$checkout" clean -ffdq \
	|| die "clean_failed: could not clear leftovers from $checkout"
[ -f "$checkout/Makefile" ] || die "missing_makefile: App $app_rev does not provide Makefile"
"$app_make" -C "$checkout" --no-print-directory -n install >/dev/null 2>&1 \
	|| die "missing_install_target: App $app_rev does not provide make install"

printf 'app install: App main %s\n' "$app_rev"
printf 'app install: checkout %s\n' "$checkout"
printf 'app install: running make install; its output reports destinations\n'
if "$app_make" -C "$checkout" --no-print-directory install; then
	:
else
	status=$?
	printf 'app install: install_failed: App make install exited %s\n' "$status" >&2
	exit "$status"
fi
printf 'app install: complete; see the App install output above for destinations\n'
