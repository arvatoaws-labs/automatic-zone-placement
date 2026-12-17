# syntax=docker/dockerfile:1

# --- build: static (musl) binary, dependency metadata embedded for vulnerability scanners ---
FROM rust:1.100-alpine AS build
RUN apk add --no-cache musl-dev \
    && cargo install --locked cargo-auditable@0.7.4
WORKDIR /build

# Build the dependencies in a separate layer, so source changes do not rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs \
    && cargo auditable build --release --locked \
    && rm -rf src

COPY src/ ./src/
RUN touch src/main.rs \
    && cargo auditable build --release --locked \
    && cp target/release/automatic-zone-placement /automatic-zone-placement

# --- runtime: no OS, no shell, only the binary ---
FROM scratch
COPY --from=build /automatic-zone-placement /automatic-zone-placement

# Run as non-root (same UID as before)
USER 1000:1000
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=10s --start-period=5s --retries=3 \
    CMD ["/automatic-zone-placement", "healthcheck"]
ENTRYPOINT ["/automatic-zone-placement"]
