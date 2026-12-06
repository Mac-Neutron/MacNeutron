# Mac-side tests of the Metal transport; outputs go to build/vm-work/metal.
OUT ?= $(or $(BUILD_DIR),../../build)/vm-work/metal
CFLAGS ?= -O1 -g -Wall -Wextra -std=c11 -fsanitize=address,undefined

RUSTUP_PROXIES := $(shell r=$$(command -v rustup) && dirname "$$(readlink -f "$$r")")
ifneq ($(RUSTUP_PROXIES),)
export PATH := $(PATH):$(RUSTUP_PROXIES)
endif
CARGO ?= $(or $(shell command -v cargo),$(RUSTUP_PROXIES)/cargo)

$(OUT)/ring-test: tests/ring-test.c ring.c ring.h proto.h
	mkdir -p $(OUT)
	$(CC) $(CFLAGS) -o $@ tests/ring-test.c ring.c -lpthread

ring-test: $(OUT)/ring-test
	$(OUT)/ring-test
.PHONY: ring-test

executor-test:
	$(CARGO) test --offline --locked --manifest-path ../../Cargo.toml -p mn-metal-host executor_test_suite
.PHONY: executor-test

executor-queue-test:
	$(CARGO) test --offline --locked --manifest-path ../../Cargo.toml -p mn-metal-host executor_queue_test_suite
.PHONY: executor-queue-test
