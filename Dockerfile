FROM rust:1.98.1-trixie AS build
WORKDIR /src
COPY . .
ARG MANIFEST=Cargo.toml
RUN cargo build --release --workspace --locked --manifest-path $MANIFEST --target-dir target && mkdir /out \
    && find target/release -maxdepth 1 -type f -executable -exec cp {} /out/ \;

FROM debian:trixie-slim
COPY --from=build /out/ /usr/local/bin/
WORKDIR /data
