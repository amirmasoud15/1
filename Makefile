# Simorgh — unified Rust Windows runtime. Zero external crates.
CARGO ?= cargo

.PHONY: all build release test selftest install uninstall clean doctor

all: release

build:
	$(CARGO) build

release:
	$(CARGO) build --release

test:
	$(CARGO) test

# Run the same correctness checks without cargo (inside the built binary).
selftest: release
	./target/release/simorgh selftest

doctor: release
	./target/release/simorgh doctor

install: release
	./install.sh

uninstall:
	./uninstall.sh

clean:
	$(CARGO) clean
