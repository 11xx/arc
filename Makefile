.PHONY: build test lint publication

build:
	cargo build --all-targets

test:
	cargo test

lint:
	cargo clippy --all-targets -- -D warnings
	cargo fmt --check

publication:
	@set -e; \
	unset GIT_INDEX_FILE; \
	status=$$(git status --porcelain --untracked-files=normal --ignore-submodules=none); \
	test -z "$$status" || { echo "publication requires a clean checkout" >&2; exit 1; }; \
	head=$$(git rev-parse --verify HEAD); \
	master=$$(git rev-parse --verify refs/heads/master); \
	test "$$head" = "$$master" || { echo "publication requires HEAD to match local master" >&2; exit 1; }; \
	python3 .arc/test-binary.py sandbox; \
	arc publication --target master --revision "$$head" $(if $(filter 1,$(SKIP_GREEN)),--skip-green)
