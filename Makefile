# ducktape build + install entry points.
#
# `make node` builds the release `ducktape` binary and `make install-node`
# installs it. `make test` is the full local verification gate — run it before
# every push. The desktop app is a repository of its own, with its own install.

CARGO ?= cargo
# every build/test recipe resolves against the COMMITTED lock: two operators
# building from the same source must run the same bytes.
LOCKED ?= --locked
BIN_DEST ?= $(HOME)/.cargo/bin
UNAME_S := $(shell uname -s)

.PHONY: all node install-node test format-check ops-test clean audit

## what a build needs and cargo cannot install: rustup (the pinned toolchain and
## its wasm32 target install themselves through it) and a C compiler. The desktop
## app's own build checks for the libraries the app links.
.PHONY: prereqs
prereqs:
	@missing=""; \
	command -v rustup >/dev/null || missing="$$missing rustup"; \
	command -v cc >/dev/null || missing="$$missing cc"; \
	[ -z "$$missing" ] || { \
	  echo "missing build prerequisites:$$missing" >&2; \
	  exit 1; }

## build every workspace crate (the default target)
all: prereqs
	$(CARGO) build $(LOCKED) --workspace

## release build of the node
node: prereqs
	$(CARGO) build $(LOCKED) --release -p node-bin

## the `ducktape` binary into $(BIN_DEST), with git-remote-duck and git-duck
## linked to it. The binary embeds no wasm: a network's programs are files the
## founding file names, and a joiner receives them over state sync.
install-node: prereqs
	$(CARGO) build $(LOCKED) --release -p node-bin
	mkdir -p "$(BIN_DEST)"
	install -m 0755 target/release/ducktape "$(BIN_DEST)/"
	ln -sf ducktape "$(BIN_DEST)/git-remote-duck"
	ln -sf ducktape "$(BIN_DEST)/git-duck"

## the full LOCAL verification gate: the rust workspace (the daemon suites in
## crates/noded spawn real nodes over localhost TCP; the consensus suites run
## a simulated network), the ops/ script tests, and a build of the `ducktape`
## binary.
# WHERE THE SUITES PUT NODE STORAGE — pinned to disk, on purpose. On a host
# where /tmp is tmpfs a leaked storage directory is RAM; under target/ it is
# disk, and the rm -rf reclaims the previous run's leftovers.
TEST_TMPDIR := $(CURDIR)/target/test-tmp

test:
# The reclaim may not fail the gate: a first run has nothing to clean.
	-rm -rf "$(TEST_TMPDIR)" 2>/dev/null
	mkdir -p "$(TEST_TMPDIR)"
	TMPDIR="$(TEST_TMPDIR)" $(CARGO) test $(LOCKED) --workspace
	$(MAKE) --no-print-directory ops-test
# `cargo test` builds the TEST target, which links dev-dependencies, so a
# product path reaching for a dev-only crate compiles under every test lane
# and breaks only the BINARY.
	$(CARGO) build $(LOCKED) -p node-bin

## the workspace is as rustfmt writes it, and the vendored crates' lock holds the versions the root lock ships.
format-check:
	$(CARGO) fmt --all -- --check
	python3 ops/check-vendored-lock.py

## the scripts under ops/: each one parses, and each test beside one passes, offline.
# PYTHONDONTWRITEBYTECODE because `__pycache__` beside a tracked script is
# untracked litter the gate would leave in everyone's `git status`.
ops-test:
	@for script in $$(git grep -lE '^\#!.*(bash|sh)$$' -- ops); do bash -n "$$script" || exit 1; done
	@for test in $$(git ls-files 'ops/*-test.py'); do \
	  echo "$$test"; PYTHONDONTWRITEBYTECODE=1 python3 "$$test" || exit 1; done

## the supply-chain tripwire: RustSec advisories and yanked crates against the
## committed Cargo.lock, under `deny.toml` — where every carried advisory is
## listed WITH the reason it is carried and what would clear it. Needs
## `cargo deny` and network, so it is not part of the offline `test` gate; run
## it when the lock moves.
audit:
	$(CARGO) deny check advisories

clean:
	$(CARGO) clean
