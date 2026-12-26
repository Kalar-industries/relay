SHELL := /bin/bash
export GOWORK := off
export GOFLAGS := -mod=readonly
export PYTHONOPTIMIZE :=
VULNCHECK := golang.org/x/vuln/cmd/govulncheck@v1.11.0

.NOTPARALLEL:
.PHONY: build check scan release race

build:
	go build -trimpath -o cpa-launcher .

check: build
	go mod verify
	go vet ./...
	go test -race -count=1 ./...
	python3 -I verify_core_upgrade.py
	python3 -I verify_routing.py ./cpa-launcher
	python3 -I verify_account_models.py ./cpa-launcher
	python3 -I verify_migration.py ./cpa-launcher
	python3 -I verify.py

scan: build
	go run $(VULNCHECK) ./...
	go run $(VULNCHECK) -mode binary ./cpa-launcher

race:
	bash race.sh

release: check scan race
	codesign --verify --strict ./cpa-launcher
	mkdir -p dist
	install -m 0755 cpa-launcher dist/cpa-launcher
	cd dist && shasum -a 256 cpa-launcher > SHA256SUMS
	cd dist && shasum -a 256 -c SHA256SUMS

.PHONY: desktop desktop-check

desktop-check:
	cd desktop && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked

desktop: build
	cd desktop && cargo build --locked --release
	plutil -lint desktop/Info.plist
	mkdir -p dist/Relay.app/Contents/{MacOS,Resources}
	install -m 0644 desktop/Info.plist dist/Relay.app/Contents/
	install -m 0644 desktop/Relay.icns dist/Relay.app/Contents/Resources/
	install -m 0755 desktop/target/release/relay cpa-launcher dist/Relay.app/Contents/MacOS/
	codesign --force --sign - dist/Relay.app/Contents/MacOS/cpa-launcher
	codesign --force --sign - dist/Relay.app
	codesign --verify --deep --strict dist/Relay.app

.PHONY: desktop-smoke

desktop-smoke: build
	cd desktop && RELAY_CATALOG_SYNC=off RELAY_LAUNCHER="$(CURDIR)/cpa-launcher" cargo test --locked -- --ignored
