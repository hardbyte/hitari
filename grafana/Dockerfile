# Only holds the plugin's files. An init container copies /plugin into Grafana's plugins.
FROM node:22-slim AS frontend
WORKDIR /src
COPY package.json package-lock.json ./
RUN npm ci
COPY tsconfig.json rollup.config.mjs ./
COPY src src
RUN npm run build

FROM golang:1.27 AS backend
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY backend backend
RUN CGO_ENABLED=0 go build -ldflags '-s -w' -o "/out/gpx_hitari_linux_$(go env GOARCH)" ./backend

FROM busybox:stable
COPY --from=frontend /src/dist /plugin
COPY --from=backend /out /plugin
