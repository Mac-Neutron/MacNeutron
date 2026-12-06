# Mac-side tests of the Metal transport; outputs go to build/vm-work/metal.
W := $(or $(BUILD_DIR),../../build)/vm-work
OUT ?= $(W)/metal
CFLAGS ?= -O1 -g -Wall -Wextra -std=c11 -fsanitize=address,undefined

RUSTUP_PROXIES := $(shell r=$$(command -v rustup) && dirname "$$(readlink -f "$$r")")
ifneq ($(RUSTUP_PROXIES),)
export PATH := $(PATH):$(RUSTUP_PROXIES)
endif
CARGO ?= $(or $(shell command -v cargo),$(RUSTUP_PROXIES)/cargo)

LIBGUEST_RING := $(W)/cargo-target-metal-guest-ring/release/libmn_metal_guest.a
$(LIBGUEST_RING): guest/Cargo.toml $(wildcard guest/src/*.rs) ../../Cargo.lock
	mkdir -p $(dir $(patsubst %/,%,$(dir $(LIBGUEST_RING))))
	$(CARGO) build --offline --locked --release --manifest-path ../../Cargo.toml --target-dir $(dir $(patsubst %/,%,$(dir $(LIBGUEST_RING)))) -p mn-metal-guest --no-default-features --features ring

$(OUT)/ring-test: tests/ring-test.c $(LIBGUEST_RING) ring.h proto.h
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) -o $@ tests/ring-test.c $(LIBGUEST_RING) -lpthread

ring-test: $(OUT)/ring-test
	$(OUT)/ring-test
.PHONY: ring-test

executor-test:
	$(CARGO) test --offline --locked --manifest-path ../../Cargo.toml -p mn-metal-host executor_test_suite
.PHONY: executor-test

executor-queue-test:
	$(CARGO) test --offline --locked --manifest-path ../../Cargo.toml -p mn-metal-host executor_queue_test_suite
.PHONY: executor-queue-test
