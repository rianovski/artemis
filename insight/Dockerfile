# Artemis Insight: one image with the API and the web it serves.
#   docker build -t artemis-insight .
FROM node:22-alpine AS web
WORKDIR /src
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build

FROM golang:1.27-alpine AS api
WORKDIR /src
COPY api/go.mod api/go.sum ./
RUN go mod download
COPY api/ ./
RUN CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o /out/artemis-insight ./cmd/artemis-insight

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=api /out/artemis-insight /artemis-insight
COPY --from=web /src/dist /web
ENV ARTEMIS_LISTEN=:8080 ARTEMIS_WEB_DIR=/web
EXPOSE 8080
USER nonroot
ENTRYPOINT ["/artemis-insight"]
