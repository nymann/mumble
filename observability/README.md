# mumble observability stack

Prometheus + Grafana for the metrics mumble exposes at
`http://127.0.0.1:9091/metrics` (the `PrometheusMetricsSink`).

Works unchanged under `podman compose` or `docker compose`.

## Run

```sh
podman machine start                    # one-time on macOS
cd observability
podman compose up -d
# Grafana:    http://127.0.0.1:3000   (anonymous admin, no login)
# Prometheus: http://127.0.0.1:9090
podman compose down                     # stop; volume data persists
podman compose down -v                  # wipe history (delete volumes)
```

The Grafana instance is provisioned with:

- a Prometheus data source (uid `prometheus`, pointing at the in-network
  `prometheus:9090`),
- a "mumble" dashboard folder, auto-loaded from
  `grafana/dashboards/mumble.json`.

## What gets scraped

Prometheus is configured to scrape one target,
`host.containers.internal:9091`, every 15 seconds. That's the gateway
hostname Podman (4.x+) and Docker Desktop both expose for the host
machine, so the container reaches `mumble` running natively on the Mac.

If `host.containers.internal` doesn't resolve on your machine (older
Podman, unusual network setup), the workaround is to add an
`extra_hosts` entry to `compose.yml`:

```yaml
    extra_hosts:
      - "host.containers.internal:host-gateway"
```

Modern Podman handles it natively, so you shouldn't need this on
current installs.

## Overriding mumble's bind address

By default `mumble` listens on `127.0.0.1:9091`. Override with the
`MUMBLE_METRICS_ADDR` env var:

```sh
MUMBLE_METRICS_ADDR=0.0.0.0:9091 cargo run --release
```

If the port is already taken (e.g. another exporter is running), mumble
logs a warning and skips the HTTP server; counters still update
internally, the JSONL sink keeps writing, and the binary itself keeps
running.
