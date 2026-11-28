.PHONY: check

# Single check command: format, lints, Rust tests and acceptance script syntax.
check:
	@if [ -f Cargo.toml ]; then \
		cargo fmt --all -- --check && \
		cargo clippy --workspace --all-targets --locked -- -D warnings && \
		cargo test --workspace --locked; \
	else \
		echo "check: no Cargo workspace yet"; \
	fi
	@if ls acceptance/*.py >/dev/null 2>&1; then \
		python3 -c 'import ast, sys; [ast.parse(open(f).read(), f) for f in sys.argv[1:]]' acceptance/*.py; \
	fi
