# Direct3D forwarding's generated tables and their tests (M2); outputs go to build/vm-work/d3d-gen.
ROOT := $(abspath ../..)
W := $(or $(BUILD_DIR),$(ROOT)/build)/vm-work
GEN := $(W)/d3d-gen
I := $(or $(BUILD_DIR),$(ROOT)/build)/dxmt-native/install/include-native
NT := $(ROOT)/vm/dxmt-native/tests
WM := $(ROOT)/vm/metal/wm
DXMT := $(or $(BUILD_DIR),$(ROOT)/build)/wine-arm64-src/dxmt/src
CFLAGS ?= -O1 -g -Wall -Wextra -std=gnu2x -fsanitize=address,undefined
INC := -DDXMT_GUEST_VM -DMN_WM_GUEST -I$(I) -I$(DXMT)/winemetal -I$(DXMT)/airconv -I$(ROOT)/vm/metal -I$(WM) -I$(WM)/tests -I$(GEN)

RUSTUP_PROXIES := $(shell r=$$(command -v rustup) && dirname "$$(readlink -f "$$r")")
ifneq ($(RUSTUP_PROXIES),)
export PATH := $(PATH):$(RUSTUP_PROXIES)
endif
CARGO ?= $(or $(shell command -v cargo),$(RUSTUP_PROXIES)/cargo)
CARGO_TARGET_FULL := $(W)/cargo-target-metal-wm-full
LIBHOST_FULL := $(CARGO_TARGET_FULL)/release/libmn_metal_host.a
HOST_SRCS := $(wildcard $(ROOT)/vm/metal/host/Cargo.toml $(ROOT)/vm/metal/host/src/*.rs $(ROOT)/vm/metal/host/src/wm/*.rs)
GUEST_SRCS := $(wildcard $(ROOT)/vm/metal/guest/Cargo.toml $(ROOT)/vm/metal/guest/src/*.rs)
CARGO_TARGET_D3D_GUEST := $(W)/cargo-target-d3d-guest
LIBD3DGUEST := $(CARGO_TARGET_D3D_GUEST)/release/libmn_d3d_guest.a
D3D_GUEST_SRCS := $(wildcard $(ROOT)/vm/d3d/guest/Cargo.toml $(ROOT)/vm/d3d/guest/src/*.rs)
CARGO_TARGET_D3D := $(W)/cargo-target-d3d
LIBD3DHOST := $(CARGO_TARGET_D3D)/release/libmn_d3d_host.a
D3D_HOST_SRCS := $(wildcard $(ROOT)/vm/d3d/host/Cargo.toml $(ROOT)/vm/d3d/host/src/*.rs $(ROOT)/vm/d3d/host/src/dispatch/*.rs) $(HOST_SRCS) $(D3D_GUEST_SRCS)

$(LIBD3DGUEST): $(D3D_GUEST_SRCS) $(ROOT)/Cargo.lock
	mkdir -p $(CARGO_TARGET_D3D_GUEST)
	$(CARGO) build --offline --locked --release --manifest-path $(ROOT)/Cargo.toml --target-dir $(CARGO_TARGET_D3D_GUEST) -p mn-d3d-guest

$(LIBHOST_FULL): $(HOST_SRCS) $(GUEST_SRCS) $(ROOT)/Cargo.lock
	mkdir -p $(CARGO_TARGET_FULL)
	$(CARGO) build --offline --locked --release --manifest-path $(ROOT)/Cargo.toml --target-dir $(CARGO_TARGET_FULL) -p mn-metal-host --no-default-features --features wm-guest-winemetal

$(LIBD3DHOST): $(D3D_HOST_SRCS) $(GUEST_SRCS) $(ROOT)/Cargo.lock
	mkdir -p $(CARGO_TARGET_D3D)
	$(CARGO) build --offline --locked --release --manifest-path $(ROOT)/Cargo.toml --target-dir $(CARGO_TARGET_D3D) -p mn-d3d-host --no-default-features --features wm-guest-winemetal

$(GEN)/objc_try_call.o: $(WM)/host/objc_try_call.m $(WM)/host/dispatch.h
	mkdir -p $(GEN)
	$(CC) $(CFLAGS) -c -o $@ $<

$(GEN)/calls.c: gen.py rules.txt
	python3 -W error::ResourceWarning gen.py --headers $(I) --rules rules.txt --out $(GEN) calls

# The guest's layouts the generator computed against the native headers': it compiles, or a size or offset differs.
layout: $(GEN)/calls.c
	clang++ -std=c++17 -fsyntax-only -include $(NT)/native-prelude.h -I$(NT)/include -I$(I)/d3d12 -I$(I)/windows \
	  -I$(I)/directx -I$(I) $(GEN)/layout.cpp
	@echo "layout: ok"
.PHONY: layout

# The bytes initial data and updates carry (M4 Task 4: mn-d3d-guest), natively.
formats-test: $(LIBD3DGUEST)
	mkdir -p $(GEN)
	clang++ -std=c++17 -O1 -g -Wall -Werror -Wno-extern-c-compat -fsanitize=address,undefined -include $(NT)/native-prelude.h \
	  -I$(NT)/include -I$(I)/d3d12 -I$(I)/windows -I$(I)/directx -I$(I) -o $(GEN)/formats-test tests/formats-test.cpp $(LIBD3DGUEST)
	$(GEN)/formats-test
.PHONY: formats-test

# The host's calls into native DXMT (generated stubs.cpp), with DXMT's own flags: they must compile warning-free.
DXMT_CXXFLAGS := -std=c++17 -Wno-extern-c-compat -DWIDL_EXPLICIT_AGGREGATE_RETURNS -include $(NT)/native-prelude.h -I$(NT)/include \
  -I$(I)/d3d12 -I$(I)/windows -I$(I)/directx -I$(I) -I$(DXMT)/util -I$(DXMT)/d3d12 -I$(DXMT)/d3d11 -I$(GEN) -Ihost -Iguest
$(GEN)/stubs.o: $(GEN)/calls.c host/stubs.h
	clang++ $(DXMT_CXXFLAGS) -O1 -g -Wall -Werror -Wno-extern-c-compat -c -o $@ $(GEN)/stubs.cpp
stubs: $(GEN)/stubs.o
	@echo "stubs: ok"
.PHONY: stubs

LOOP_SRC := $(addprefix $(WM)/, calls.c tests/loopback.c tests/sequence.c tests/galloc-cases.c)
$(GEN)/roundtrip: tests/roundtrip.c $(GEN)/calls.c $(LOOP_SRC) $(WM)/calls.h $(WM)/marshal.h $(GEN)/objc_try_call.o $(LIBHOST_FULL)
	$(CC) $(CFLAGS) $(INC) -o $@ tests/roundtrip.c $(GEN)/calls.c $(GEN)/roundtrip-cases.c $(LOOP_SRC) $(GEN)/objc_try_call.o $(LIBHOST_FULL) \
	  -framework AppKit -framework Foundation -framework Metal -framework QuartzCore -lpthread

roundtrip: $(GEN)/roundtrip
	$(GEN)/roundtrip
.PHONY: roundtrip

# The host dispatcher on native DXMT (dispatch-test.c), beside Wine's winemetal.so as macneutron-vm runs them.
NATIVE_LIB := $(or $(BUILD_DIR),$(ROOT)/build)/dxmt-native/install/lib
$(GEN)/native.o: host/native.cpp host/stubs.h guest/formats.h $(GEN)/calls.c
	clang++ $(DXMT_CXXFLAGS) -O1 -g -Wall -Werror -Wno-extern-c-compat -fsanitize=address,undefined -c -o $@ host/native.cpp
$(GEN)/stubs-asan.o: $(GEN)/calls.c host/stubs.h
	clang++ $(DXMT_CXXFLAGS) -O1 -g -Wall -Werror -Wno-extern-c-compat -fsanitize=address,undefined -c -o $@ $(GEN)/stubs.cpp
$(GEN)/dispatch-test: tests/dispatch-test.c host/dispatch.h mn_d3d.h $(GEN)/calls.c $(GEN)/native.o \
  $(GEN)/stubs-asan.o $(LOOP_SRC) $(WM)/marshal.h $(GEN)/objc_try_call.o $(LIBD3DHOST)
	$(CC) $(CFLAGS) $(INC) -I. -c -o $(GEN)/dispatch-test.o tests/dispatch-test.c
	$(CC) $(CFLAGS) $(INC) -I. -o $@ $(GEN)/dispatch-test.o \
	  $(GEN)/calls.c $(GEN)/ifaces.c \
	  $(GEN)/native.o $(GEN)/stubs-asan.o $(LOOP_SRC) $(GEN)/objc_try_call.o $(LIBD3DHOST) \
	  -framework AppKit -framework Foundation -framework Metal -framework QuartzCore -lpthread -lc++

dispatch-test: $(GEN)/dispatch-test
	make -s -C $(WM) metal-host
	DXMT_LOG_PATH=none $(GEN)/dispatch-test $(W)/metal-host $(NATIVE_LIB)
.PHONY: dispatch-test

# Enhanced barriers as legacy ones (DXMT's d3d12_barrier_legacy.hpp, which the guest's Barrier uses too), natively.
barrier-test:
	clang++ -std=c++17 -O1 -g -Wall -Werror -Wno-extern-c-compat -fsanitize=address,undefined -include $(NT)/native-prelude.h \
	  -I$(NT)/include -I$(I)/d3d12 -I$(I)/windows -I$(I)/directx -I$(I) -I$(DXMT)/d3d12 -o $(GEN)/barrier-test tests/barrier-test.cpp
	$(GEN)/barrier-test
.PHONY: barrier-test

# Events hash chains, doubly-linked relays, and UAF-safe end() fast-skip.
events-test:
	$(CARGO) test --offline --locked --manifest-path $(ROOT)/Cargo.toml -p mn-d3d-host events::tests
.PHONY: events-test

test: layout roundtrip barrier-test events-test
	I="$(I)" python3 -W error::ResourceWarning -m unittest discover -s tests -p 'test_*.py'
.PHONY: test
