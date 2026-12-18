# Host-side (macOS) builds of the Steam forwarding pieces; outputs go to build/vm-work/steam-forward.
OUT ?= $(or $(BUILD_DIR),../../build)/vm-work/steam-forward
CFLAGS ?= -O2 -g -Wall -Wextra -Wno-missing-field-initializers -std=c11

RUSTUP_PROXIES := $(shell r=$$(command -v rustup) && dirname "$$(readlink -f "$$r")")
ifneq ($(RUSTUP_PROXIES),)
export PATH := $(PATH):$(RUSTUP_PROXIES)
endif
CARGO ?= $(or $(shell command -v cargo),$(RUSTUP_PROXIES)/cargo)

$(OUT)/marshal-test: tests/marshal-test.c $(OUT)/libmn_steam_guest_marshal.a marshal.h wire.h
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) -fsanitize=address,undefined -o $@ tests/marshal-test.c $(OUT)/libmn_steam_guest_marshal.a

marshal-test: $(OUT)/marshal-test
	$(OUT)/marshal-test
.PHONY: marshal-test

# lsteamclient (the tree the Mac bridge is built from), Wine's headers, the Mac Unix half.
LSC ?= $(or $(BUILD_DIR),../../build)/wine-arm64-src/lsteamclient/lsteamclient
WINEINC ?= $(or $(BUILD_DIR),../../build)/wine-arm64-src/wine/include
MAC_UNIXLIB ?= $(or $(BUILD_DIR),../../build)/wine-arm64/wine.app/Contents/Resources/lib/wine/aarch64-unix/lsteamclient.so
LSCFLAGS = -DWINE_UNIX_LIB -I. -I$(LSC) -I$(WINEINC) -Wno-unused-parameter -Wno-sign-compare -Wno-pragma-pack -Wno-macro-redefined

$(OUT)/descriptors.c: gen.py $(LSC)/unixlib_generated.h $(LSC)/unixlib.h
	mkdir -p $(OUT)
	python3 -I gen.py $(LSC) $(OUT)

$(OUT)/guest_table.c: $(OUT)/descriptors.c

GUEST_SRCS := guest/Cargo.toml $(wildcard guest/src/*.rs)
CARGO_TARGET_ROOT := $(abspath $(OUT)/..)
HOST_RUSTFLAGS := --remap-path-prefix=$(abspath ../..)=. --remap-path-prefix=$(HOME)=~
LINUX_RUSTFLAGS := -C relocation-model=pic --remap-path-prefix=$(abspath ../..)=. --remap-path-prefix=$(HOME)=~

$(OUT)/libmn_steam_guest_marshal.a: $(GUEST_SRCS) ../../Cargo.toml ../../Cargo.lock
	mkdir -p $(OUT)
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../Cargo.toml --target-dir $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-marshal -p mn-steam-guest
	cp $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-marshal/release/libmn_steam_guest.a $@

$(OUT)/libmn_steam_guest_client.a: $(GUEST_SRCS) ../../Cargo.toml ../../Cargo.lock
	mkdir -p $(OUT)
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../Cargo.toml --target-dir $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-client -p mn-steam-guest --features client
	cp $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-client/release/libmn_steam_guest.a $@

$(OUT)/linux-libs/x86_64/libmn_steam_guest_marshal.a: $(GUEST_SRCS) ../../Cargo.toml ../../Cargo.lock
	mkdir -p $(@D)
	RUSTFLAGS="$(LINUX_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../Cargo.toml --target x86_64-unknown-linux-gnu --target-dir $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-marshal -p mn-steam-guest
	cp $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-marshal/x86_64-unknown-linux-gnu/release/libmn_steam_guest.a $@

$(OUT)/linux-libs/x86_64/libmn_steam_guest_client.a: $(GUEST_SRCS) ../../Cargo.toml ../../Cargo.lock
	mkdir -p $(@D)
	RUSTFLAGS="$(LINUX_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../Cargo.toml --target x86_64-unknown-linux-gnu --target-dir $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-client -p mn-steam-guest --features client
	cp $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-client/x86_64-unknown-linux-gnu/release/libmn_steam_guest.a $@

$(OUT)/linux-libs/x86_64/libmn_steam_guest_wine.a: $(GUEST_SRCS) ../../Cargo.toml ../../Cargo.lock
	mkdir -p $(@D)
	RUSTFLAGS="$(LINUX_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../Cargo.toml --target x86_64-unknown-linux-gnu --target-dir $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-wine -p mn-steam-guest --features wine
	cp $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-wine/x86_64-unknown-linux-gnu/release/libmn_steam_guest.a $@

$(OUT)/linux-libs/i686/libmn_steam_guest_marshal.a: $(GUEST_SRCS) ../../Cargo.toml ../../Cargo.lock
	mkdir -p $(@D)
	RUSTFLAGS="$(LINUX_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../Cargo.toml --target i686-unknown-linux-gnu --target-dir $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-marshal -p mn-steam-guest
	cp $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-marshal/i686-unknown-linux-gnu/release/libmn_steam_guest.a $@

$(OUT)/linux-libs/i686/libmn_steam_guest_wine.a: $(GUEST_SRCS) ../../Cargo.toml ../../Cargo.lock
	mkdir -p $(@D)
	RUSTFLAGS="$(LINUX_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../Cargo.toml --target i686-unknown-linux-gnu --target-dir $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-wine -p mn-steam-guest --features wine
	cp $(CARGO_TARGET_ROOT)/cargo-target-steam-guest-linux-wine/i686-unknown-linux-gnu/release/libmn_steam_guest.a $@

guest-libs: $(OUT)/linux-libs/x86_64/libmn_steam_guest_marshal.a \
            $(OUT)/linux-libs/x86_64/libmn_steam_guest_client.a \
            $(OUT)/linux-libs/x86_64/libmn_steam_guest_wine.a \
            $(OUT)/linux-libs/i686/libmn_steam_guest_marshal.a \
            $(OUT)/linux-libs/i686/libmn_steam_guest_wine.a
.PHONY: guest-libs

$(OUT)/descriptors.o: $(OUT)/descriptors.c marshal.h
	$(CC) $(CFLAGS) $(LSCFLAGS) -c -o $@ $<

# gen.py's arrays: none of them goes out as one element (tests/gen-check.py).
gen-check:
	python3 -I tests/gen-check.py $(LSC)
.PHONY: gen-check

# mn-steam-host with its ntdll.so stand-in and a copy of the Mac Unix half, together in $(OUT)/host.
$(OUT)/host/ntdll.so: ntdll/Cargo.toml ntdll/src/lib.rs
	mkdir -p $(OUT)/host
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) rustc --offline --release --manifest-path ../../Cargo.toml --target-dir $(OUT)/cargo-target -p mn-steam-ntdll -- -Clink-arg=-Wl,-install_name,@rpath/ntdll.so
	cp $(OUT)/cargo-target/release/libmn_steam_ntdll.dylib $@
$(OUT)/host/lsteamclient.so: $(MAC_UNIXLIB)
	mkdir -p $(OUT)/host
	cp $< $@
$(OUT)/host/mn-steam-host: host/Cargo.toml host/src/main.rs host/src/lib.rs $(OUT)/descriptors.o $(OUT)/host/ntdll.so $(OUT)/host/lsteamclient.so
	touch host/src/main.rs
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) rustc --offline --release --manifest-path ../../Cargo.toml --target-dir $(OUT)/cargo-target -p mn-steam-host --bin mn-steam-host -- -Clink-arg=$(abspath $(OUT)/descriptors.o) -Clink-arg=$(abspath $(OUT)/host/ntdll.so) -Clink-arg=-Wl,-rpath,@executable_path
	cp $(OUT)/cargo-target/release/mn-steam-host $@
$(OUT)/host-client: tests/host-client.c tests/script.c $(OUT)/descriptors.c $(OUT)/libmn_steam_guest_client.a
	$(CC) $(CFLAGS) $(LSCFLAGS) -o $@ tests/host-client.c tests/script.c $(OUT)/descriptors.c $(OUT)/libmn_steam_guest_client.a

# The host as macneutron-vm runs it: a bundle (Contents/MacOS: the binary, its ntdll.so stand-in, the Mac Unix half)
# with the cross-architecture entitlement and MacNeutron's provisioning profile, which the kernel needs before it maps
# the WoW64 calls' region below 4 GiB. Signed when MACNEUTRON_SIGN_IDENTITY and MACNEUTRON_PROVISIONING_PROFILE are set
# (release.sh signs its copy again), ad hoc otherwise: then 32-bit calls are unavailable.
HOST_APP = $(OUT)/host/mn-steam-host.app
HOST_ENT = ../../release/entitlements/mn-steam-host.plist
# The signing variables the bundle was made with, rewritten only when they change: exporting them after an ad hoc
# build signs it again.
HOST_SIGN = $(OUT)/host/.signing
$(HOST_SIGN): FORCE
	@mkdir -p $(@D); printf '%s\n' "$$MACNEUTRON_SIGN_IDENTITY" "$$MACNEUTRON_PROVISIONING_PROFILE" > $@.new; \
	  if cmp -s $@.new $@; then rm $@.new; else mv $@.new $@; fi
FORCE:
.PHONY: FORCE
$(HOST_APP): $(OUT)/host/mn-steam-host $(OUT)/host/ntdll.so $(OUT)/host/lsteamclient.so host-Info.plist $(HOST_ENT) \
             $(HOST_SIGN)
	@# Every symbol the Mac Unix half takes from ntdll.so is the stand-in's: mn-steam-host loads it with RTLD_NOW, and
	@# one missing (0.9.0's RtlUTF8ToUnicodeN) stopped every VM game's Steam.
	@nm -um $(OUT)/host/lsteamclient.so | sed -n 's/.* external _\([^ ]*\) (from @rpath\/ntdll.so)$$/\1/p' | sort > $(OUT)/host/.ntdll-wanted
	@nm -gU $(OUT)/host/ntdll.so | sed -n 's/.* _\([^ ]*\)$$/\1/p' | sort > $(OUT)/host/.ntdll-has
	@m=$$(comm -23 $(OUT)/host/.ntdll-wanted $(OUT)/host/.ntdll-has); \
	  [ -z "$$m" ] || { echo "mn-steam-host: ntdll/src/lib.rs lacks what lsteamclient.so takes from ntdll.so:" $$m >&2; exit 1; }
	rm -rf $@ && mkdir -p $@/Contents/MacOS
	cp host-Info.plist $@/Contents/Info.plist
	cp $(OUT)/host/mn-steam-host $(OUT)/host/ntdll.so $(OUT)/host/lsteamclient.so $@/Contents/MacOS/
	if [ -n "$$MACNEUTRON_SIGN_IDENTITY" ] && [ -n "$$MACNEUTRON_PROVISIONING_PROFILE" ]; then \
	  cp -X "$$MACNEUTRON_PROVISIONING_PROFILE" $@/Contents/embedded.provisionprofile && \
	  codesign -f -s "$$MACNEUTRON_SIGN_IDENTITY" --options runtime $@/Contents/MacOS/ntdll.so $@/Contents/MacOS/lsteamclient.so && \
	  codesign -f -s "$$MACNEUTRON_SIGN_IDENTITY" --options runtime --entitlements $(HOST_ENT) $@; \
	else codesign -f -s - $@; fi

host: $(HOST_APP) $(OUT)/host-client
.PHONY: host
$(OUT)/offline-test: tests/offline-test.c $(OUT)/descriptors.c $(OUT)/guest_table.c $(OUT)/libmn_steam_guest_client.a
	$(CC) $(CFLAGS) $(LSCFLAGS) -o $@ tests/offline-test.c $(OUT)/descriptors.c $(OUT)/guest_table.c $(OUT)/libmn_steam_guest_client.a
offline-test: $(OUT)/offline-test
	$(OUT)/offline-test
.PHONY: offline-test
path-test:
	$(CARGO) test --offline --manifest-path ../../Cargo.toml -p mn-steam-ntdll
.PHONY: path-test
