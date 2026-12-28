STRIDE ?= 1
FAULT ?= interrupted
export RUST_TEST_THREADS ?= $(if $(CI),4,1)

ifneq ($(shell docker version --format '{{.Server.Os}}' 2> /dev/null),linux)
COVERAGE := 25
endif

.PHONY: prove prove-databases prove-full-disk bench

prove:
	VOLUMEBACK_STRIDE=$(STRIDE) cargo test --locked --test cli -- --nocapture $(FAULT)

prove-databases:
	VOLUMEBACK_DATABASES=yes cargo test --locked --test cli -- --nocapture --test-threads 2 databases::

prove-full-disk:
	cargo build --locked
	$(if $(filter 0,$(shell id -u)),,sudo) tests/prove/full-disk.sh target/debug/volumeback

bench:
	cargo bench --locked
