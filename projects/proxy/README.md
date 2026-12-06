# doup-proxy

The proxy every doup plugin reaches the network through. Plugins never see a secret, only a placeholder that the proxy
swaps for the real value in the headers of requests to the secret's hosts. On top of that it enforces each plugin's
allow & deny rules, keeps a shared HTTP response cache & mints short lived credentials with OIDC.

Inspired by [Dependabot's proxy](https://github.com/dependabot/proxy), itself built on
[goproxy](https://github.com/elazarl/goproxy).

## Two ways in, one pipeline

```text
           doup (the host)
┌──────────────────────────────────────────────────┐
│ WASM plugin ──wasi:http──▶ Session::send ─────────┼──▶ upstream, at the IP the policy allowed
│                               │                  │
│ host-api.run ──┐              ▼                  │
└────────────────┼──── $DOUP_CACHE_DIR/proxy ◀─────┼──┐ bind mount
                 ▼                                    │
 docker:  [internal network doup-<random>, isolated gateway]
          plugin's container ──HTTP(S)_PROXY──▶ doup-proxy (sidecar) ──bridge──▶ upstream
          (trusts /etc/doup/ca.pem)              (MITM with a throwaway CA)
```

- **In process** (feature `client`): the plugin host hands every `wasi:http` request of a WASM plugin to
  `session::Session::send`. The host already holds the request in plain text, so there's no MITM, no CA & no docker.
- **As a sidecar** (feature `server`, the `doup-proxy` binary): every container a plugin runs with `host-api.run` gets a
  proxy of its own, on a new internal docker network that only the two of them are on. The proxy is the container's only
  route anywhere. It intercepts HTTPS with a throwaway CA, so the requests within are treated exactly like the in
  process ones.

Both get the same `spec::SessionSpec` for a plugin, so it sees the same placeholders, rules & cache either way. A bot
admin may turn the proxy off with `proxy.disabled: true` in the bot config, then neither exists: plugins reach the
network directly & get the real secrets.

`Session::send`, a port of `forward()` in doup-bun's TypeScript proxy, handles every request:

1. Upgrades (eg: websockets) & requests with more than one `Host` are refused.
2. The host is resolved & the first address the policy allows is picked, see [rules](#rules). The request is sent to
   exactly that address, so a second DNS lookup can't send it elsewhere. What a host resolved to is remembered for 30
   seconds (`policy::caching_resolver`), as a lookup in a docker container can take ~50ms.
3. Placeholders are found in the request's headers, as is or within base64/base64url, eg: the credentials of
   `Authorization: Basic ...`. A request carrying a placeholder to anywhere but its secret's `hosts` is refused, as is
   one in plain HTTP to a public address, where anyone on the way could read it. Otherwise the placeholders are swapped
   for the real values (an OIDC secret is minted on first use).
4. A `GET` may be answered from the [cache](#cache), which only ever sees placeholders.
5. Hop-by-hop headers are dropped both ways, & real secret values in the response's headers (eg: an echoed token) are
   swapped back for their placeholders.
6. Every request is logged, see `spec::LogEntry`. The host emits them as tracing events on the `doup::proxy` target,
   `debug` when allowed & `warn` when denied or failed. URLs never hold a secret.

Connections upstream are reused (`upstream::Upstream`), per host & address, for up to 30 seconds idle, as a new one
costs a TCP & a TLS handshake, often more than the request itself. HTTP/2 is used where the server offers it, so
requests made at once share one connection. The sidecar offers HTTP/2 within its tunnels too, so clients that speak it
(eg: cargo, through curl) multiplex their requests rather than queueing them on a couple of HTTP/1 connections.

A refused request gets a `403` (or `400`/`501`) from the proxy itself, with the reason in its `text/plain` body & the
`X-Doup-Reason` header. When the upstream can't be reached, a container gets a `502` & a WASM plugin the matching
`wasi:http` error code.

## Rules

`network.allow`, `network.deny` & a secret's `hosts` are lists of rules, see `rules`:

| Rule                     | Matches                                                  |
| ------------------------ | -------------------------------------------------------- |
| `example.com`            | exactly that host                                        |
| `*.example.com`          | any subdomain of example.com, but not example.com itself |
| `1.2.3.4`, `::1`         | exactly that IP address                                  |
| `10.0.0.0/8`, `fd00::/8` | any IP address in that range                             |
| `example.com:8443`       | a host or IP address, on that port only                  |
| `[::1]:8080`             | an IPv6 address, on that port only                       |

`deny` always wins. An empty `allow` allows every destination, a non-empty one only those it matches. The bot config's
`network.allow` (`bot_allow` in a `spec::SessionSpec`) works the same way but is a ceiling on top of a plugin's `allow`:
when it isn't empty a destination must match both, so a repo's config can't widen it. Addresses that are not on the
internet (loopback, private, link-local like cloud metadata, reserved, ...) are refused even when allowed, unless an
IP/CIDR rule or a host rule without a wildcard (in either list) explicitly allows them. So a plugin can't reach the
docker host, other containers or `169.254.169.254`, including through DNS that it controls. The `hosts` of a plugin's
secrets (without a wildcard) count as explicitly allowing their own non-public addresses too, eg: a GitHub Enterprise
server on a private network, as only the bot config sets them. They never add to `allow`.

## Secrets & OIDC

A secret is a value, or an `spec::OidcCredential` the proxy mints a short lived token from, with the same providers &
exchanges as Dependabot's proxy: `azure` (Azure DevOps via Entra ID), `jfrog`, `aws` (CodeArtifact, via
`AssumeRoleWithWebIdentity` & SigV4), `cloudsmith` & `gcp` (workload identity federation, optionally impersonating a
service account). The ID token comes from GitHub Actions (`ACTIONS_ID_TOKEN_REQUEST_URL` & `_TOKEN`, which need the
`id-token: write` permission). A token is reused until it's within 5 minutes of expiring (4 for direct GCP tokens). The
in process proxy mints one per plugin per repo & every sidecar its own.

The proxy's own requests (OIDC exchanges, ID tokens) are not a plugin's, so no rules apply to them.

## Cache

`cache::ResponseCache` is a shared HTTP cache (RFC 9111, via [`http-cache-semantics`]) of `GET` responses, in
`$DOUP_CACHE_DIR/proxy` (by default `~/.cache/doup/proxy` or the OS's equivalent). It's shared by the host & every
sidecar (bind mounted at `/cache`), & kept between runs of doup. `doup cache info` shows it, `doup cache clear --proxy`
empties it.

- Only `200` responses that a shared cache may store are stored. Requests carrying a secret count as authorized, so
  their responses are only stored when explicitly cacheable (eg: `public`). A response that sets a cookie is only stored
  when explicitly cacheable & the cookie is never replayed.
- Stale responses are revalidated with `If-None-Match`/`If-Modified-Since`. When the answer can't be used to reuse the
  cached response, it's forgotten & the request is sent again as the plugin made it, so a plugin never gets a `304` it
  didn't ask for.
- Responses larger than `max_entry_size` (default 100 MiB) aren't stored, & the least recently used are evicted once it
  holds more than `max_size` (default 1 GiB).
- Several processes use it at once (incl. through Docker Desktop's file sharing), so there's no database: each entry is
  a JSON file (`entries/<sha256 of the URL>.json`, its mtime when it was last used) replaced atomically, & each body a
  file of its own (`bodies/<random>`), so replacing an entry never changes a body someone is reading. Orphaned bodies
  are swept after an hour.

[`http-cache-semantics`]: https://crates.io/crates/http-cache-semantics

## The sidecar

The host (see `doup_plugin_host::network` & `host::container_runner`) runs the proxy for each container like so:

1. Docker Engine 28 or newer is required, for isolated bridge gateways, which keep the host off the plugin's network.
2. Creates an internal network `doup-<random>` with isolated gateways, labelled `dev.doup.managed=true`.
3. Creates the proxy's container on it, aliased `doup-proxy`, & connects it to the default `bridge`, its route to the
   internet. It runs with every capability dropped, `no-new-privileges`, a read-only root fs, as the cache dir's owner,
   with the cache dir mounted at `/cache`.
4. Starts it attached & writes its `spec::ProxyConfig` to its stdin, as one line of JSON. The config holds the secrets,
   so they're never in the env, the args, `docker inspect` or on disk. It includes the proxy's address on the internal
   network, the only address it listens on (port 3128).
5. The proxy replies with `{"ready":{"version":...,"ca_cert_pem":...}}` on stdout, then a `{"log":{...}}` line for every
   request, or `{"error":{"message":...}}` if it can't start.
6. Runs the plugin's container on the internal network only, with the CA mounted read-only at `/etc/doup/ca.pem` &
   `doup_proxy::proxy_env()`: `HTTP(S)_PROXY`, `http(s)_proxy`, an empty `NO_PROXY`, & `SSL_CERT_FILE`,
   `NODE_EXTRA_CA_CERTS`, `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO` & `REQUESTS_CA_BUNDLE` pointing at the CA. These win over
   the plugin's own env. Tools with settings of their own are up to the plugin, eg: `CARGO_HTTP_CAINFO`.
7. Afterwards, whatever happened, removes the container, closes the proxy's stdin (it exits on EOF), removes the proxy &
   the network. A run that's cancelled part way removes them in the background. A doup that's killed can leave them
   behind, find them with `docker network ls --filter label=dev.doup.managed=true`.

A plugin with `network: false` gets no proxy & its containers `--network none`.

## The image

`ghcr.io/brad-jones/doup/proxy:<version>`, a static (musl) `doup-proxy` binary `FROM scratch`, for `linux/amd64` &
`linux/arm64`. Each doup runs the image of its own version, pulled when missing. The bot config's `proxy.image`
overrides it.

- `task build:proxy:image` builds it locally from source (inside docker, so no musl toolchain is needed), tagged as the
  image this version of doup runs, so a local build of doup uses it.
- CI builds the static binaries in the musl jobs (`task build:proxy`) & `scripts/publish-proxy.ts` packages them with
  the `release` stage of the [Dockerfile](./Dockerfile) on release.

## Features

| Feature  | Gives                                                                                       |
| -------- | ------------------------------------------------------------------------------------------- |
| _(none)_ | `rules` & `spec`, enough to validate config, used by `doup-config`.                         |
| `client` | the request pipeline: `session`, `policy`, `secrets`, `oidc`, `cache`, `upstream`, `fetch`. |
| `server` | `ca`, `server` & the `doup-proxy` binary.                                                   |

## Testing

`tests/server.rs` drives the MITM server end to end against local upstreams (HTTP & HTTPS). The plugin host's
`proxied_containers_only_reach_the_network_through_their_proxy` test runs a real sidecar when `DOUP_TEST_PROXY_IMAGE`
names a proxy image, eg: after `task build:proxy:image`:

```sh
DOUP_TEST_PROXY_IMAGE=ghcr.io/brad-jones/doup/proxy:<version> pixi run -- mbx test -p doup-plugin-host --lib proxied
```

### Benchmarks

Two ignored tests measure the proxy against the real crates.io sparse index, so need the network. `task bench` runs
both:

- `task bench:proxy`: `tests/bench.rs`, the in process proxy (as WASM plugins use it), with & without the cache.
- `task bench:proxy:sidecar`: `bench_cargo_through_the_sidecar` in the plugin host, `cargo update` in a container
  through a real sidecar compared to no proxy at all. Builds the proxy's image first & needs docker.

The index is behind a CDN, so expect a fair bit of variance between runs.
