# Mac-side parts and tests of winemetal forwarding (milestone 4b-1); outputs go to build/vm-work.
ROOT := $(abspath ../../..)
W := $(or $(BUILD_DIR),$(ROOT)/build)/vm-work
OUT ?= $(W)/metal
HOST := $(W)/metal-host
WINEMETAL := $(or $(BUILD_DIR),$(ROOT)/build)/wine-arm64/wine.app/Contents/Resources/lib/wine/aarch64-unix/winemetal.so
DXMT := $(or $(BUILD_DIR),$(ROOT)/build)/wine-arm64-src/dxmt/src
CFLAGS ?= -O1 -g -Wall -Wextra -std=gnu2x -fsanitize=address,undefined
INC := -DDXMT_GUEST_VM -DMN_WM_GUEST -I$(DXMT)/winemetal -I$(DXMT)/airconv -I.. -I.
FW := -framework AppKit -framework Foundation -framework Metal -framework QuartzCore -lpthread

RUSTUP_PROXIES := $(shell r=$$(command -v rustup) && dirname "$$(readlink -f "$$r")")
ifneq ($(RUSTUP_PROXIES),)
export PATH := $(PATH):$(RUSTUP_PROXIES)
endif
CARGO ?= $(or $(shell command -v cargo),$(RUSTUP_PROXIES)/cargo)
CARGO_TARGET := $(W)/cargo-target-metal
LIBHOST := $(CARGO_TARGET)/release/libmn_metal_host.a
LIBHOST_CORE := $(W)/cargo-target-metal-wm-core/release/libmn_metal_host.a
LIBHOST_FULL := $(W)/cargo-target-metal-wm-full/release/libmn_metal_host.a
HOST_SRCS := $(wildcard ../host/Cargo.toml ../host/src/*.rs ../host/src/wm/*.rs)
GUEST_SRCS := $(wildcard ../guest/Cargo.toml ../guest/src/*.rs)
MACNEUTRON_CPU ?= apple-m5
HOST_RUSTFLAGS := --remap-path-prefix=$(ROOT)=. --remap-path-prefix=$(HOME)=~ -Ctarget-cpu=$(if $(filter generic,$(MACNEUTRON_CPU)),apple-m1,$(MACNEUTRON_CPU))

$(LIBHOST): $(HOST_SRCS) ../../../Cargo.lock
	mkdir -p $(CARGO_TARGET)
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../../Cargo.toml --target-dir $(CARGO_TARGET) -p mn-metal-host --no-default-features

$(LIBHOST_CORE): $(HOST_SRCS) $(GUEST_SRCS) ../../../Cargo.lock
	mkdir -p $(W)/cargo-target-metal-wm-core
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../../Cargo.toml --target-dir $(W)/cargo-target-metal-wm-core -p mn-metal-host --no-default-features --features wm-guest-core

$(LIBHOST_FULL): $(HOST_SRCS) $(GUEST_SRCS) ../../../Cargo.lock
	mkdir -p $(W)/cargo-target-metal-wm-full
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) build --offline --locked --release --manifest-path ../../../Cargo.toml --target-dir $(W)/cargo-target-metal-wm-full -p mn-metal-host --no-default-features --features wm-guest-winemetal

$(OUT)/objc_try_call.o: host/objc_try_call.m host/dispatch.h
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) -c -o $@ $<

# The shipped winemetal.so beside stand-ins for the Wine libraries it links (its LC_RPATH has @loader_path/).
$(HOST)/ntdll.so: ../ntdll/Cargo.toml ../ntdll/src/lib.rs ../../../Cargo.lock
	mkdir -p $(HOST) $(CARGO_TARGET)
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) rustc --offline --locked --release --manifest-path ../../../Cargo.toml --target-dir $(CARGO_TARGET) -p mn-metal-ntdll -- -Clink-arg=-Wl,-install_name,@rpath/ntdll.so
	cp $(CARGO_TARGET)/release/libmn_metal_ntdll.dylib $@
$(HOST)/winemac.so: $(wildcard ../winemac/Cargo.toml ../winemac/src/*.rs) ../../../Cargo.lock
	mkdir -p $(HOST) $(CARGO_TARGET)
	RUSTFLAGS="$(HOST_RUSTFLAGS)" $(CARGO) rustc --offline --locked --release --manifest-path ../../../Cargo.toml --target-dir $(CARGO_TARGET) -p mn-metal-winemac -- -Clink-arg=-Wl,-install_name,@rpath/winemac.so
	cp $(CARGO_TARGET)/release/libmn_metal_winemac.dylib $@
$(HOST)/winemetal.so: $(WINEMETAL)
	mkdir -p $(HOST)
	cp $(WINEMETAL) $@
metal-host: $(HOST)/ntdll.so $(HOST)/winemac.so $(HOST)/winemetal.so
.PHONY: metal-host

$(OUT)/host-test: tests/host-test.c tests/sequence.c tests/sequence.h calls.c tests/loopback.c $(OUT)/objc_try_call.o $(LIBHOST)
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) $(INC) -o $@ tests/host-test.c tests/sequence.c calls.c tests/loopback.c $(OUT)/objc_try_call.o $(LIBHOST) $(FW)

host-test: metal-host $(OUT)/host-test
	$(OUT)/host-test $(HOST)
.PHONY: host-test

$(OUT)/handles-test: tests/handles-test.c calls.c tests/loopback.c handles.h ../proto.h $(OUT)/objc_try_call.o $(LIBHOST_CORE)
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) $(INC) -o $@ tests/handles-test.c calls.c tests/loopback.c $(OUT)/objc_try_call.o $(LIBHOST_CORE) $(FW)

handles-test: $(OUT)/handles-test
	$(OUT)/handles-test
.PHONY: handles-test

MARSHAL_SRC := calls.c tests/loopback.c
$(OUT)/marshal-test: tests/marshal-test.m $(MARSHAL_SRC) calls.h marshal.h handles.h notify.h ../proto.h $(OUT)/objc_try_call.o $(LIBHOST_CORE)
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) $(INC) -o $@ tests/marshal-test.m $(MARSHAL_SRC) $(OUT)/objc_try_call.o $(LIBHOST_CORE) $(FW)

marshal-test: $(OUT)/marshal-test
	MN_WM_CACHE_DIR=$(OUT)/cache-test $(OUT)/marshal-test
.PHONY: marshal-test

# The guest's code and the host's in one process (tests/loopback.c), against the real winemetal.so.
LOOP_SRC := calls.c tests/loopback.c tests/sequence.c tests/galloc-cases.c
$(OUT)/memory-test: tests/memory-test.m $(LOOP_SRC) calls.h marshal.h handles.h notify.h guest/galloc.h ../proto.h $(OUT)/objc_try_call.o $(LIBHOST_FULL)
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) $(INC) -o $@ tests/memory-test.m $(LOOP_SRC) $(OUT)/objc_try_call.o $(LIBHOST_FULL) $(FW)

# The field kinds Direct3D forwarding adds (M2 Task 3), on memory-test's loopback.
$(OUT)/kinds-test: tests/kinds-test.c $(LOOP_SRC) calls.h marshal.h handles.h notify.h ../proto.h $(OUT)/objc_try_call.o $(LIBHOST_FULL)
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) $(INC) -o $@ tests/kinds-test.c $(LOOP_SRC) $(OUT)/objc_try_call.o $(LIBHOST_FULL) $(FW)

kinds-test: metal-host $(OUT)/kinds-test
	$(OUT)/kinds-test
.PHONY: kinds-test

memory-test: metal-host $(OUT)/memory-test
	$(OUT)/memory-test $(HOST)
.PHONY: memory-test

# The game window (milestone 4c): the stand-in winemac.so under the real winemetal.so, its slots called directly.
$(OUT)/window-test: tests/window-test.m calls.c tests/loopback.c $(OUT)/objc_try_call.o $(LIBHOST)
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) $(INC) -o $@ tests/window-test.m calls.c tests/loopback.c $(OUT)/objc_try_call.o $(LIBHOST) $(FW)

window-test: metal-host $(OUT)/window-test
	$(OUT)/window-test $(HOST)
	MN_SCREEN=1600x1000 $(OUT)/window-test $(HOST)
.PHONY: window-test
