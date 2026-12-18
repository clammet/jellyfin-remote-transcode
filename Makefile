PLUGIN = Jellyfin.Plugin.RemoteTranscode.dll
PACKAGE_DIR = dist
BUNDLE = $(PACKAGE_DIR)/RemoteTranscode
PACKAGE_NAME = RemoteTranscode-$(shell uname -s)-$(shell uname -m)
CARGO_MANIFEST = transport/Cargo.toml
PI_TARGET = aarch64-unknown-linux-musl
BINARY = transport/target/$(if $(JRT_TARGET),$(JRT_TARGET)/)release/jrt
APP = $(PACKAGE_DIR)/Remote Transcode.app
SWIFT = swiftc -target $(shell uname -m)-apple-macosx14.0 -parse-as-library -module-cache-path dist/swift-cache
SIGN_IDENTITY ?= -

.PHONY: package package-pi transport plugin app check check-app integration

package: transport plugin
	mkdir -p $(BUNDLE)
	install -m 755 $(BINARY) $(BUNDLE)/jrt
	install -m 644 plugin/bin/Release/net10.0/$(PLUGIN) $(BUNDLE)/$(PLUGIN)
	COPYFILE_DISABLE=1 tar -czf dist/$(PACKAGE_NAME).tar.gz -C $(PACKAGE_DIR) RemoteTranscode/$(PLUGIN) RemoteTranscode/jrt

ifeq ($(shell uname -s)$(JRT_TARGET),Darwin)
package: app
check: check-app
endif

$(PACKAGE_DIR)/AppIcon.icns: macos/AppIcon.svg
	mkdir -p $(PACKAGE_DIR)/AppIcon.iconset
	set -e; for size in 16 32 128 256 512; do \
		base="$(PACKAGE_DIR)/AppIcon.iconset/icon_$${size}x$${size}"; \
		sips -s format png -Z $$size "$<" --out "$$base.png" >/dev/null; \
		sips -s format png -Z $$((2 * size)) "$<" --out "$$base@2x.png" >/dev/null; \
	done
	iconutil -c icns $(PACKAGE_DIR)/AppIcon.iconset -o $@

app: transport $(PACKAGE_DIR)/AppIcon.icns
	mkdir -p "$(APP)/Contents/MacOS" "$(APP)/Contents/Resources"
	install -m 644 macos/Info.plist "$(APP)/Contents/Info.plist"
	$(if $(APP_BUILD),plutil -replace CFBundleVersion -string "$(APP_BUILD)" "$(APP)/Contents/Info.plist")
	install -m 644 $(PACKAGE_DIR)/AppIcon.icns "$(APP)/Contents/Resources/AppIcon.icns"
	install -m 644 macos/AppIcon.svg "$(APP)/Contents/Resources/AppIcon.svg"
	install -m 755 $(BINARY) "$(APP)/Contents/MacOS/jrt"
	$(SWIFT) -O macos/*.swift -o "$(APP)/Contents/MacOS/RemoteTranscode"
	codesign --force --sign "$(SIGN_IDENTITY)" "$(APP)/Contents/MacOS/jrt"
	codesign --force --sign "$(SIGN_IDENTITY)" "$(APP)"
	codesign --verify --strict --deep "$(APP)"

check-app:
	plutil -lint macos/Info.plist
	$(SWIFT) -warnings-as-errors -typecheck macos/*.swift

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
