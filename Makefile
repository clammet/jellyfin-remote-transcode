PLUGIN = Jellyfin.Plugin.RemoteTranscode.dll
PACKAGE_DIR = dist
BUNDLE = $(PACKAGE_DIR)/RemoteTranscode
PACKAGE_NAME = RemoteTranscode-$(shell uname -s)-$(shell uname -m)
CARGO_MANIFEST = transport/Cargo.toml
PI_TARGET = aarch64-unknown-linux-musl
BINARY = transport/target/$(if $(JRT_TARGET),$(JRT_TARGET)/)release/jrt

.PHONY: package package-pi transport plugin check integration

package: transport plugin
	mkdir -p $(BUNDLE)
	install -m 755 $(BINARY) $(BUNDLE)/jrt
	install -m 644 plugin/bin/Release/net10.0/$(PLUGIN) $(BUNDLE)/$(PLUGIN)
	COPYFILE_DISABLE=1 tar -czf dist/$(PACKAGE_NAME).tar.gz -C $(PACKAGE_DIR) RemoteTranscode/$(PLUGIN) RemoteTranscode/jrt

package-pi:
	CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld $(MAKE) package JRT_TARGET=$(PI_TARGET) PACKAGE_DIR=dist/linux-arm64 PACKAGE_NAME=RemoteTranscode-Linux-arm64

transport:
	cargo build --manifest-path $(CARGO_MANIFEST) --locked --release $(if $(JRT_TARGET),--target $(JRT_TARGET))

plugin:
	dotnet build plugin -c Release $(DOTNET_FLAGS)

check: plugin
	cargo fmt --manifest-path $(CARGO_MANIFEST) --check
	cargo clippy --manifest-path $(CARGO_MANIFEST) --locked --all-targets -- -D warnings
	cargo test --manifest-path $(CARGO_MANIFEST) --locked

integration: package
	python3 tests/transport.py
	python3 tests/jellyfin.py
