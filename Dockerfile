FROM rust:1-alpine@sha256:5c7584b1eeb97b488e5124358520a0d1b00925a0a54c53b00d1175b1947430ef AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ src/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release --bin feather && \
    cp target/release/feather /feather

FROM alpine:3.23@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
WORKDIR /work
RUN apk add --no-cache bash jq python3 ripgrep '!pyc' && \
    adduser -D -u 65532 -h /state agent && chown agent /work
COPY --from=build /feather /feather
COPY examples/ /bundle/
COPY LICENSE /LICENSE
ENV HOME=/state TMPDIR=/state FEATHER_HOME=/state
USER 65532:65532
ENTRYPOINT ["/feather", "--config", "/bundle/settings.json"]
CMD ["--check"]
