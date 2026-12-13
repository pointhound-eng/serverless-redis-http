# syntax=docker/dockerfile:1
FROM rust:1.98.1-bookworm AS builder
WORKDIR /build
COPY Cargo.* ./
COPY src/ src/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked && cp target/release/srh /srh

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=builder /srh /srh
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/srh"]
