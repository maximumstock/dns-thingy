build:
	cargo build --all-features --all-targets
test:
	cargo test --all-features --all-targets -- --nocapture
build-release:
	cargo build --release
benchmark-fishtank:
	dnspyre -s "192.168.0.113:53" -c 4 -t A --recurse --no-color https://raw.githubusercontent.com/Tantalor93/dnspyre/master/data/1000-domains
benchmark-nixpi:
	dnspyre -s "192.168.0.121:53" -c 4 -t A --recurse --no-color https://raw.githubusercontent.com/Tantalor93/dnspyre/master/data/1000-domains
benchmark-local:
	dnspyre -s "127.0.0.1:53000" -c 4 -t A --recurse --no-color https://raw.githubusercontent.com/Tantalor93/dnspyre/master/data/1000-domains
benchmark-all: build-release
	./benchmarks/run.sh
tidy:
	cargo fmt && cargo clippy -- -D warnings
build-docker:
	docker buildx build --no-cache -f Dockerfile -t dns-thingy:latest .
dev:
	RUST_BACKTRACE=1 cargo watch -w crates -x "run --bin dns-block-tokio"
