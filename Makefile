APP := dist/expose-desk.app
BIN := $(APP)/Contents/MacOS/expose-desk
SRC := Cargo.toml Cargo.lock scripts/bundle.sh $(shell find src web packaging -type f)

.PHONY: help cert bundle server run stop status link check fmt clippy test test-web clean

help: ## Show this list
	@awk -F ':.*## ' '/^[a-z-]+:.*## / { printf "  make %-9s %s\n", $$1, $$2 }' Makefile

cert: ## Make a certificate one time, so that new builds keep the macOS permissions
	./scripts/cert.sh

bundle: $(BIN) ## Build dist/expose-desk.app (set SIGN_IDENTITY to sign it)

# Rebuilds only after a change, because a new build without the certificate loses the macOS permissions.
$(BIN): $(SRC)
	./scripts/bundle.sh

server: cert ## Set the URL of your expose-rs server (asks for it)
	@$(MAKE) bundle # after the certificate is there
	@echo "Paste the URL of your expose-rs server (wss://host/token), then press Return."
	@$(BIN) config set server -

run: cert ## Build, restart the app, show the link and QR code (options: ARGS="--fps 30")
	@$(MAKE) bundle # after the certificate is there
	@$(BIN) stop 2>/dev/null; for i in $$(seq 50); do pgrep -qx expose-desk || break; sleep 0.1; done
	$(BIN) start $(ARGS)

stop: ## Stop the tunnel and quit the app
	$(BIN) stop

status: ## Show the tunnel, viewer and permissions
	$(BIN) status

link: ## Show the link and a new QR code
	$(BIN) link

check: fmt clippy test test-web ## Run all checks (faster: make -j4 check)

fmt:
	cargo fmt --check
	cargo fmt --check --manifest-path qr/Cargo.toml

clippy:
	cargo clippy --all-targets --target-dir target/clippy -- -D warnings
	cargo clippy --manifest-path qr/Cargo.toml --target-dir target/clippy -- -D warnings

test:
	cargo test

test-web:
	node --test web-tests/*.test.js

clean: ## Delete build output
	cargo clean
	rm -rf dist
