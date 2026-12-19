# syntax=docker/dockerfile:1

# Built on the machine's own architecture and cross-compiled to the target,
# which is much faster than emulating the target. Zig is the C cross-compiler
# for the bundled SQLite.
FROM --platform=$BUILDPLATFORM rust:1-alpine AS build
RUN apk add --no-cache musl-dev zig && cargo install --locked cargo-zigbuild
ARG TARGETARCH
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-musl ;; \
        arm64) target=aarch64-unknown-linux-musl ;; \
        *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && rustup target add "$target" \
    && cargo zigbuild --release --locked -p dockersync --target "$target" \
    && cp "target/$target/release/dockersync" /dockersync \
    && mkdir /data

FROM scratch
COPY --from=build /dockersync /usr/local/bin/dockersync
# An empty data folder owned by the user below, so a new volume starts writable.
COPY --from=build --chown=10001:10001 /data /data
USER 10001:10001
ENV DOCKERSYNC_DATA=/data
VOLUME /data
# 8470 is the sync API. 8471 serves shared notes, when sharing is switched on.
EXPOSE 8470 8471
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/dockersync", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/dockersync"]
CMD ["serve"]
