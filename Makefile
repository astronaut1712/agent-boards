# Common tasks for agent-boards. Run `make` to list them.
#
#   make install                  # install to ~/.cargo/bin
#   make install PREFIX=~/.local  # install to ~/.local/bin
#   make run ARGS="list --json"   # pass arguments to agent-boards
#   make install-notch            # macOS: agent-boards plus the notch app in ~/Applications

CARGO ?= cargo
PREFIX ?=
ARGS ?=

ROOT_FLAG = $(if $(PREFIX),--root $(PREFIX))

# The notch app (macOS, Swift): built into target/, installed into NOTCH_DIR.
NOTCH_APP = target/AgentNotch.app
NOTCH_DIR ?= $(HOME)/Applications
# The Macs to build it for; NOTCH_ARCHS="arm64 x86_64" makes one app for both.
NOTCH_ARCHS ?= $(shell uname -m)
# Where the app finds agent-boards: wherever `make install` puts it. Empty: the usual places.
AGENT_BOARDS_BIN ?= $(if $(PREFIX),$(PREFIX)/bin,$(HOME)/.cargo/bin)/agent-boards
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

.DEFAULT_GOAL := help
.PHONY: help build run test lint fmt install uninstall clean notch install-notch uninstall-notch

help: ## List the available targets
	@grep -E '^[a-zA-Z_-]+:.*## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*## "} {printf "  %-16s %s\n", $$1, $$2}'

build: ## Build the optimized binary (target/release/agent-boards)
	$(CARGO) build --release

run: ## Run the dashboard from source; pass flags with ARGS="..."
	$(CARGO) run -- $(ARGS)

test: ## Run the test suite
	$(CARGO) test

lint: ## Check formatting and run clippy with warnings as errors
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets -- -D warnings

fmt: ## Format the code
	$(CARGO) fmt

install: ## Install agent-boards (set PREFIX to change the location)
	$(CARGO) install --path . --locked $(ROOT_FLAG)

uninstall: ## Remove the installed binary
	$(CARGO) uninstall agent-boards $(ROOT_FLAG)

clean: ## Remove build artifacts
	$(CARGO) clean

notch: ## macOS: build the notch app (target/AgentNotch.app)
	@command -v swiftc >/dev/null || { echo "swiftc not found: run xcode-select --install"; exit 1; }
	mkdir -p $(NOTCH_APP)/Contents/MacOS
	for arch in $(NOTCH_ARCHS); do \
		swiftc -O -swift-version 5 -target $$arch-apple-macos13.0 notch/AgentNotch.swift -o target/AgentNotch-$$arch || exit 1; \
	done
	lipo -create $(NOTCH_ARCHS:%=target/AgentNotch-%) -output $(NOTCH_APP)/Contents/MacOS/AgentNotch
	cp notch/Info.plist $(NOTCH_APP)/Contents/Info.plist
	plutil -replace CFBundleShortVersionString -string "$(VERSION)" $(NOTCH_APP)/Contents/Info.plist
	plutil -replace AgentBoardsPath -string "$(AGENT_BOARDS_BIN)" $(NOTCH_APP)/Contents/Info.plist
	codesign --force --sign - $(NOTCH_APP)

install-notch: install notch ## macOS: install agent-boards and the notch app, then start it
	mkdir -p $(NOTCH_DIR)
	-pkill -x AgentNotch
	rm -rf $(NOTCH_DIR)/AgentNotch.app
	cp -R $(NOTCH_APP) $(NOTCH_DIR)/
	open $(NOTCH_DIR)/AgentNotch.app

uninstall-notch: ## macOS: quit and remove the notch app
	-pkill -x AgentNotch
	rm -rf $(NOTCH_DIR)/AgentNotch.app
