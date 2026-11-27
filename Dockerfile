# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Multi-architecture index for the official Rust 1.99.1 / Alpine 3.24 image.
FROM rust:1.99.1-alpine3.24@sha256:44819b27be4c97b0e4d7203bd2e02c4820f97700211b6a37fb4c246a2de59383 AS build
RUN apk add --no-cache build-base
WORKDIR /source
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
COPY bindings ./bindings
COPY test-support ./test-support
# An explicit target keeps host proc macros separate from the static executable.
RUN target="$(rustc -vV | sed -n 's/^host: //p')" \
    && cargo build --locked --release -p reify-cli --target "$target" \
    && mkdir -p /out /runtime/tmp \
    && chmod 1777 /runtime/tmp \
    && cp "target/$target/release/reify" /out/reify
COPY LICENSE-MIT LICENSE-APACHE /runtime/licenses/
RUN chmod 755 /runtime/licenses \
    && chmod 444 /runtime/licenses/LICENSE-MIT /runtime/licenses/LICENSE-APACHE

FROM scratch AS runtime
LABEL org.opencontainers.image.title="Reify" \
      org.opencontainers.image.description="Website API discovery and typed MCP gateway" \
      org.opencontainers.image.source="https://github.com/qvost/reify" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"
COPY --from=build --chmod=555 /out/reify /reify
COPY --from=build /runtime/ /
USER 65532:65532
ENV HOME=/tmp REIFY_PROFILE_DIR=/profiles
EXPOSE 8080
STOPSIGNAL SIGTERM
ENTRYPOINT ["/reify"]
CMD ["serve", "--host", "0.0.0.0", "--port", "8080"]
