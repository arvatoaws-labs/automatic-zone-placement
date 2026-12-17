# syntax=docker/dockerfile:1

# --- build: static (musl) binary, dependency metadata embedded for vulnerability scanners ---
# The rust:alpine image already contains musl-dev and gcc, no packages need to be installed.
FROM rust:1.100-alpine AS build
RUN cargo install --locked cargo-auditable@0.7.4
WORKDIR /build
ARG TARGETPLATFORM

COPY Cargo.toml Cargo.lock ./
COPY src/ ./src/

# The cargo registry and the target directory are BuildKit cache mounts, so rebuilds reuse the
# compiled dependencies without a separate dependency-only build step.
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=azp-target-${TARGETPLATFORM},target=/build/target \
    cargo auditable build --release --locked \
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
