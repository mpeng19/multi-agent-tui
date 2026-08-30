BIN := agentdeck
VERSION := $(shell git describe --tags --always --dirty 2>/dev/null | sed 's/^v//')

.PHONY: build install uninstall run fmt fmt-check lint test check clean

build:
	cargo build --release

install:
	cargo install --path . --locked

uninstall:
	cargo uninstall $(BIN)

run: build
	./target/release/$(BIN)

fmt:
	cargo fmt

fmt-check:
	cargo fmt --check

lint:
	cargo clippy --all-targets -- -D warnings

test:
	cargo test

check: fmt-check lint test build

clean:
	cargo clean

version:
	@echo $(VERSION)
