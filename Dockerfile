FROM rust:1.100.1-slim-trixie AS builder

# Parallel compiler processes. Two keep the build under 1 GB of memory.
ARG JOBS=2

WORKDIR /src
COPY . .

# The cache mounts keep the compiled dependencies between builds, so a change
# in Shoelace only recompiles Shoelace.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --jobs "$JOBS" \
    && install -s -D target/release/shoelace /out/shoelace

FROM debian:trixie-slim

COPY --from=builder /out/shoelace /usr/local/bin/shoelace

USER 1000:1000
WORKDIR /data
ENV SHOELACE_CONFIG=/data/shoelace.toml
EXPOSE 8080
CMD ["shoelace"]
