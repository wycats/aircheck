# syntax=docker/dockerfile:1
FROM docker.io/library/rust:1.96-trixie AS builder
WORKDIR /src

ARG AIRCHECK_GIT_SHA=unknown
ENV AIRCHECK_GIT_SHA=${AIRCHECK_GIT_SHA}

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release -p aircheck-cli --locked

FROM docker.io/library/debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/aircheck /usr/local/bin/aircheck

ENTRYPOINT ["/usr/local/bin/aircheck"]
