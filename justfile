set shell := ["sh", "-cu"]
set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]

default:
    vx just check

toolchain-ci:
    vx just --version
    vx lock --check

check:
    vx cargo fmt --all -- --check
    vx cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
    vx cargo test --workspace --no-default-features --locked
    vx cargo test -p personal-agent-core --no-default-features --features policy --locked
    vx cargo test -p personal-agent-core --no-default-features --features projection --locked
    vx cargo test -p personal-agent-core --no-default-features --features voice --locked
    vx cargo test -p personal-agent-core --no-default-features --features memory --locked
    vx cargo test -p personal-agent-core --no-default-features --features readiness --locked
    vx cargo test -p personal-agent-core --no-default-features --features kv-cache --locked
    vx cargo test -p personal-agent-core --no-default-features --features service --locked
    vx cargo test -p personal-agent-core --no-default-features --features http-adapter --locked
    vx cargo test --workspace --all-features --locked
    vx cargo run --manifest-path examples/clean_consumer/Cargo.toml --locked
