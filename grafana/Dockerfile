# Only holds the plugin's files. An init container copies /plugin into Grafana's plugins. Build it from
# the root of the repository, with -f grafana/Dockerfile, as the preview uses Hītari's own rules.
FROM rust:1.98.1-slim-trixie AS preview
WORKDIR /src
RUN rustup target add wasm32-unknown-unknown
COPY core core
COPY control/src/expression.rs control/src/expression.rs
COPY grafana/preview grafana/preview
RUN cargo build --release --locked --manifest-path grafana/preview/Cargo.toml --target wasm32-unknown-unknown

FROM node:22-slim AS frontend
WORKDIR /src
COPY grafana/package.json grafana/package-lock.json ./
RUN npm ci
COPY grafana/tsconfig.json grafana/rollup.config.mjs ./
COPY grafana/src src
COPY --from=preview /src/grafana/preview/target/wasm32-unknown-unknown/release/hitari_preview.wasm preview/target/wasm32-unknown-unknown/release/
RUN npm run build

FROM golang:1.27 AS backend
WORKDIR /src
COPY grafana/go.mod grafana/go.sum ./
RUN go mod download
COPY grafana/backend backend
RUN CGO_ENABLED=0 go build -ldflags '-s -w' -o "/out/gpx_hitari_linux_$(go env GOARCH)" ./backend

FROM busybox:stable
COPY --from=frontend /src/dist /plugin
COPY --from=backend /out /plugin
