#!/usr/bin/env bash
# The unified install contract: `make install` delegates to the App at the commit its `main` names, in a checkout under target/ that ops/app/install.sh owns and repairs.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT=$ROOT/ops/app/install.sh
mkdir -p "$ROOT/target"
TEST_ROOT=$(mktemp -d "$ROOT/target/unified-install-test.XXXXXX")
trap 'rm -rf "$TEST_ROOT"' EXIT

fail() {
	printf 'FAIL: %s\n' "$*" >&2
	exit 1
}

assert_contains() {
	local needle=$1 file=$2
	grep -F -- "$needle" "$file" >/dev/null || fail "missing '$needle' in $file"
}

new_repo() {
	mkdir -p "$1"
	git -C "$1" init -q --initial-branch=main
	git -C "$1" config user.email test@example.invalid
	git -C "$1" config user.name unified-install-test
}

export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL=/dev/null

APP_REPO=$TEST_ROOT/app-repo
new_repo "$APP_REPO"
mkdir -p "$APP_REPO/src"
printf 'first\n' > "$APP_REPO/src/version"
cat > "$APP_REPO/Makefile" <<'EOF'
.PHONY: install
install:
	@mkdir -p "$(INSTALL_DEST)"
	@printf '%s\n' "$$(git rev-parse HEAD)" >> "$(INSTALL_DEST)/installed-revs"
	@printf '%s\n' "$(CARGO_TARGET_DIR)" > "$(INSTALL_DEST)/target-dir"
	@printf '%s\n' "$(CARGO_BUILD_JOBS)" > "$(INSTALL_DEST)/jobs"
	@mkdir -p "$(CARGO_TARGET_DIR)" && touch "$(CARGO_TARGET_DIR)/build-artifact"
EOF
git -C "$APP_REPO" add .
git -C "$APP_REPO" commit -qm first
FIRST=$(git -C "$APP_REPO" rev-parse HEAD)

CHECKOUT=$TEST_ROOT/checkout
DEST=$TEST_ROOT/dest
LOG=$TEST_ROOT/install.log

APP_REPO="$APP_REPO" APP_CHECKOUT_DIR="$CHECKOUT" \
	CARGO_BUILD_JOBS=2 INSTALL_DEST="$DEST" "$SCRIPT" >"$LOG" 2>&1
[ "$(git -C "$CHECKOUT" rev-parse HEAD)" = "$FIRST" ] || fail 'first install is not at main'
[ "$(<"$DEST/installed-revs")" = "$FIRST" ] || fail 'first install delegated the wrong revision'
assert_contains 'running make install' "$LOG"
target_dir=$(<"$DEST/target-dir")
[ -n "$target_dir" ] || fail 'App target not set'
case "$target_dir" in "$CHECKOUT"/*) fail 'App target inside the checkout dirties it' ;; esac
[ -e "$target_dir/build-artifact" ] || fail 'App build did not use the isolated target'
[ "$(<"$DEST/jobs")" = 2 ] || fail 'build jobs not forwarded'

git -C "$APP_REPO" checkout -q -b other
printf 'other\n' > "$APP_REPO/src/version"
git -C "$APP_REPO" commit -qam other
git -C "$APP_REPO" checkout -q main
printf 'second\n' > "$APP_REPO/src/version"
git -C "$APP_REPO" commit -qam second
SECOND=$(git -C "$APP_REPO" rev-parse HEAD)

APP_REPO="$APP_REPO" APP_CHECKOUT_DIR="$CHECKOUT" \
	INSTALL_DEST="$DEST" "$SCRIPT" >>"$LOG" 2>&1
[ "$(git -C "$CHECKOUT" rev-parse HEAD)" = "$SECOND" ] || fail 'install did not follow main'
[ "$(sed -n 2p "$DEST/installed-revs")" = "$SECOND" ] || fail 'second install delegated the wrong revision'

mkdir -p "$CHECKOUT/stale-target/release"
printf 'stale\n' > "$CHECKOUT/stale-target/release/artifact"
printf 'edited\n' > "$CHECKOUT/src/version"
APP_REPO="$APP_REPO" APP_CHECKOUT_DIR="$CHECKOUT" \
	INSTALL_DEST="$DEST" "$SCRIPT" >>"$LOG" 2>&1
[ ! -e "$CHECKOUT/stale-target" ] || fail 'leftover build output survived the install'
[ "$(<"$CHECKOUT/src/version")" = second ] || fail 'edited tracked file not restored to main'
[ "$(wc -l < "$DEST/installed-revs")" -eq 3 ] || fail 'install after a dirty checkout did not run'

if APP_REPO="$TEST_ROOT/no-longer-available" APP_CHECKOUT_DIR="$CHECKOUT" \
	INSTALL_DEST="$DEST" "$SCRIPT" >"$TEST_ROOT/gone.log" 2>&1; then
	fail 'install without the App repository succeeded'
fi
assert_contains 'fetch_failed:' "$TEST_ROOT/gone.log"
[ "$(wc -l < "$DEST/installed-revs")" -eq 3 ] || fail 'install ran without reading main'

TARGET_CHECKOUT=$TEST_ROOT/target-checkout
TARGET_DEST=$TEST_ROOT/target-dest
APP_REPO="$APP_REPO" APP_CHECKOUT_DIR="$TARGET_CHECKOUT" \
	INSTALL_DEST="$TARGET_DEST" make -C "$ROOT" -o install-node -o prereqs install >>"$LOG" 2>&1
[ "$(<"$TARGET_DEST/installed-revs")" = "$SECOND" ] || fail 'make install did not delegate to the App'
APP_REPO="$APP_REPO" APP_CHECKOUT_DIR="$TARGET_CHECKOUT" \
	INSTALL_DEST="$TARGET_DEST" make -C "$ROOT" install-app >>"$LOG" 2>&1
[ "$(wc -l < "$TARGET_DEST/installed-revs")" -eq 2 ] || fail 'standalone install-app failed'

FAIL_REPO=$TEST_ROOT/fail-repo
new_repo "$FAIL_REPO"
cat > "$FAIL_REPO/Makefile" <<'EOF'
.PHONY: install
install:
	@exit 23
EOF
git -C "$FAIL_REPO" add Makefile
git -C "$FAIL_REPO" commit -qm failing
if APP_REPO="$FAIL_REPO" APP_CHECKOUT_DIR="$TEST_ROOT/fail-checkout" \
	INSTALL_DEST="$TEST_ROOT/fail-dest" "$SCRIPT" >"$TEST_ROOT/fail.log" 2>&1; then
	fail 'App install failure was swallowed'
fi
assert_contains 'install_failed:' "$TEST_ROOT/fail.log"

NO_MAKE_REPO=$TEST_ROOT/no-make-repo
new_repo "$NO_MAKE_REPO"
printf 'no install contract\n' > "$NO_MAKE_REPO/README"
git -C "$NO_MAKE_REPO" add README
git -C "$NO_MAKE_REPO" commit -qm no-makefile
if APP_REPO="$NO_MAKE_REPO" APP_CHECKOUT_DIR="$TEST_ROOT/no-make-checkout" \
	"$SCRIPT" >"$TEST_ROOT/no-make.log" 2>&1; then
	fail 'missing App Makefile was accepted'
fi
assert_contains 'missing_makefile:' "$TEST_ROOT/no-make.log"

printf 'unified install shell tests passed\n'
