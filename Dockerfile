# Tools for checking the code, used by check.sh
FROM rust:1-trixie AS tools
RUN rustup component add clippy rustfmt \
    && cargo install --locked cargo-deny \
    && rm -rf /usr/local/cargo/registry
WORKDIR /app

# Compiling. This way, Rust does not have to be installed on the computer.
FROM rust:1-trixie AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY data ./data
COPY vendor ./vendor
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked && cp target/release/crumbscan /usr/local/bin/

# The final image: only the program and Chromium.
FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends chromium ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --no-create-home --uid 1000 crumbscan
COPY docker/chromium-policy.json /etc/chromium/policies/managed/crumbscan.json
COPY --from=build /usr/local/bin/crumbscan /usr/local/bin/crumbscan
# Nothing in the container is writable except /tmp and the folder for the results.
ENV HOME=/tmp
USER crumbscan
WORKDIR /tmp
CMD ["crumbscan"]
