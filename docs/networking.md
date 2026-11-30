# Conjet Networking

Jetstream uses Hypervisor.framework for VM execution. Internet access defaults
to `host` networking: a bundled, unprivileged `conjet-network` process translates
guest IPv4 TCP/UDP traffic into ordinary macOS sockets. New connections follow
macOS routes, including full-tunnel VPN routes. Address resolution uses the
native macOS resolver. Connecting a VPN does not require restarting the VM;
applications may need to reconnect existing connections when routes change.

The helper uses the pinned gvisor-tap-vsock stack over a private inherited Unix
socket. It has no HTTP administration API or host listening socket. Ethernet
queues in Jetstream are bounded and preserve partial writes under backpressure.
VM execution, virtio devices, and guest memory remain owned by Rust Jetstream.

Select **Profiles > Network > Internet Access**, or set this in the profile's
`config.toml` before the next VM start:

```toml
[network]
egress_mode = "host" # default; "vmnet" retains the shared NAT backend
```

`CONJET_NETWORK_EGRESS=host|vmnet` overrides the profile for a launched runtime.
`conjet network status --json` reports the active `vmNetworkMode` as
`host-sockets`, `hvf-nat`, or `unavailable`. The Docker event connection and bridge
test do not prove internet reachability.

`host.docker.internal` resolves to the Mac's loopback access point and
`gateway.docker.internal` to the guest gateway. The current host backend supports
IPv4 TCP/UDP; it does not provide external IPv6 or raw ICMP egress, automatic
system HTTP proxy discovery, or host Ethernet bridging. Docker host networking
still means the Linux VM. VPN software must allow the helper's ordinary host
connections; Conjet does not edit routes, bypass VPN policy, or add public DNS
fallbacks. If the helper fails, the VMM reports a networking error rather than
silently switching to vmnet.

The explicit `vmnet` backend retains the compatibility virtualization entitlement
for its authorization path. This does not restore the removed
Virtualization.framework VM backend.

ConjetNet publishes Docker ports from the Conjet VM to macOS localhost.

The default policy is `secure-local`: Docker-published ports bind to
`127.0.0.1` and `::1` on the Mac. A Compose or Docker request for
`0.0.0.0:PORT` is mapped to loopback by default so local dashboards, databases,
and development services are not exposed to the LAN by accident.

## Native Docker private addresses

A Native Docker internal bridge can use a custom private IPv4 pool and
an IPv6 unique local address pool with a `/64` prefix. Set `EnableIPv6`
when creating a dual-stack network. Each container endpoint may request
a static address in either pool. Conjet reports the assigned addresses
after the guest attaches the links and rejects addresses already held
by a live endpoint. Internal bridges keep traffic inside the guest.

## Native Docker host loopback

Containers on the built-in Native Docker bridge can reach Mac TCP loopback
services through `host.docker.internal` for `127.0.0.1` and
`host6.docker.internal` for `::1`. Use the port exposed by the Mac service.
The gateway names are available on the built-in bridge. A container using
`--network none` or a private custom bridge has no path through this gateway.
The guest uses its built-in IPv4 bridge to reach either Mac loopback family.

## Native Docker registry trust

To pull from a private HTTPS registry, place `registry-trust.json` and its PEM
CA bundles in the active Conjet profile directory, then restart that profile.
List each registry, blob host, and token service by its exact hostname and port.
Use portless names for image references that omit the port.

```json
{
  "authorities": {
    "registry.example.test:5443": "registry-ca.pem",
    "layers.example.test:6443": "layers-ca.pem",
    "auth.example.test:7443": "auth-ca.pem"
  },
  "token_authorities": {
    "registry.example.test:5443": "auth.example.test:7443"
  },
  "proxy": "127.0.0.1:3128"
}
```

Omit `proxy` for direct HTTPS. With a proxy configured, these requests use HTTP
CONNECT through the specified IPv4 loopback listener. TLS verifies the server
hostname against the matching CA bundle. A blob redirect to a different listed
authority starts a new TLS connection without the registry's credentials.
Each optional `token_authorities` entry sets the exact HTTPS token service
authorized to receive credentials for that registry. Both authorities require
their own entry in `authorities`. A registry without a mapping uses its own
authority for Bearer exchanges. Token requests reject redirects.
When the token service supplies an offline token during HTTPS login, the
Docker CLI can store it in a credential helper. Conjet exchanges it only
with the registry's authorized HTTPS token service and requests pull scope
for the selected repository.
The profile and trust files must belong to the user running Conjet. Use regular
files in the profile directory and remove group and world write permissions.

## Commands

```sh
conjet port list
conjet port list --json
conjet port diagnose 63000/tcp
conjet network status
conjet network status --json
conjet network bridge-test --json
conjet network bridge-switch conjet-netd-c --restart
conjet network repair
conjet doctor --repair-network
```

`conjet status` also includes a concise networking summary when the daemon is
running.

## Bind Policies

`secure-local` is the default.

```sh
conjet network policy set secure-local
```

`docker-strict` preserves Docker bind semantics. A request for `0.0.0.0:PORT`
can be reachable outside the Mac if firewall and network settings allow it.

```sh
conjet network policy set docker-strict
```

`lan-allowlist` allows LAN exposure only when both a port and CIDR are
configured.

```sh
conjet network policy set lan-allowlist \
  --allow-cidr 192.168.1.0/24 \
  --allow-port 8080
```

Restart Conjet after changing policy so running listeners adopt the new
profile configuration.

## Capabilities

The guest bridge advertises networking capabilities. TCP publishing requires
`tcp_proxy=true`. UDP publishing requires `udp_proxy=true`.

If the active guest image is older, Conjet does not create fake UDP listeners.
The port state is reported as `failed_guest_capability`, and `conjet network
status` shows the missing capability.

## Privileged Ports

Conjet first attempts a normal host bind, including for ports 80 and 443.
When the host requires privilege and returns `EACCES` or `EPERM`,
Conjet invokes the bundled `conjet-port-helper` through non-interactive
`sudo -n`, receives the already-bound socket over a private Unix socket, and
continues proxying traffic in `conjetd`.

If no cached sudo authorization or packaged helper is available, the forward is
reported as `requires_privileged_helper`. Conjet does not block the daemon on an
interactive password prompt, and it does not claim the low port is reachable
until the helper returns a bound socket.

## Live Published-Port QA

Use the live QA harness after starting the Conjet build you want to validate:

```sh
build-support/qa-published-ports-e2e.sh \
  --docker-host "unix://$CONJET_HOME/run/docker.sock" \
  --conjet .build/debug/conjet
```

The harness runs Docker `run -p`, Docker Compose `ports`, localhost readiness
checks, parallel HTTP stress, and `conjet port diagnose` evidence. Add
`--include-low-ports` only when a cached sudo session is available and localhost
ports 80 and 443 may be occupied briefly for helper validation.

## Proxy And Bridge Path

ConjetNet can run either the measured fast-path DispatchSource listener or the
SwiftNIO-class host listener. `auto` selects the measured faster
`proxy-gcd-evented` path on current local gates, while `proxy-nio` remains
available for high-concurrency comparisons.

The SwiftNIO-class host listener remains available explicitly:

```sh
CONJET_NET_PROXY_ENGINE=nio conjet start
conjet start --proxy-engine nio
```

The DispatchSource path can also be forced:

```sh
conjet start --proxy-engine gcd-evented
```

Guest bridge selection is explicit and benchmark-visible. New Conjet Core
images include both the Python fallback and the compiled helper. The selector is
written to the host bootstrap share before VM boot so bridge A/B runs do not
silently relabel one bridge as the other.

```sh
conjet start --bridge-engine conjet-netd-c
conjet network bridge-switch python-legacy --restart
conjet network bridge-switch conjet-netd-c --restart
```

ConjetNet reports benchmark-visible bridge metadata:

- `proxy_engine`: `proxy-nio` or `proxy-gcd-evented`
- `bridge_engine`: `python-legacy` or `conjet-netd-c`
- `vsock_mode`: `legacy`, `pooled`, `persistent`, or `mux`
- `guest_bridge_engine`: the active guest helper engine
- `tcp_mux_enabled`: whether TCP stream multiplexing is active
- `udp_frame_format`: `legacy` or `binary-v1`

ConjetNet v2.5 uses the compiled guest helper, `conjet-netd`, when available.
The helper advertises guest echo, metrics, binary frame, UDP binary frame, and
persistent VSOCK capabilities, and preserves Docker API passthrough to
`/var/run/docker.sock`. The host UDP proxy reuses a persistent binary guest
session for the published-port listener. TCP mux is not implemented yet; TCP
still uses the existing pooled/per-connection bridge path. The Python bridge
remains installed as a fallback for older images and for rollback.

The current fast path avoids three classes of avoidable network latency:

- The host Docker socket bridge accepts a deep connection backlog so Docker API
  bursts do not stall at the Unix socket listener.
- Host TCP bridge reads and writes wait with `poll(2)` under backpressure
  instead of micro-sleeping. This reduces tail latency and wasted CPU when many
  clients share the VSOCK bridge.
- The compiled guest helper keeps target registration protected by a global
  registry lock, but UDP send/receive work is serialized only per target. A
  slow or timing-out UDP service no longer blocks unrelated UDP published
  ports.

The v2.4 binary frame protocol is intentionally bounded and capability-gated.
It validates magic, version, frame type, payload length, and truncated frames.
Do not assume binary UDP/TCP is active unless `conjet network status --json` or
benchmark rows show `bridge_engine=conjet-netd-c` and
`udp_frame_format=binary-v1`.

## Tracking And Repair

Conjet starts with an initial reconcile of running containers, subscribes to
Docker container events, and keeps a slower periodic reconcile as a safety
repair path. Container lifecycle events use a targeted inspect path so new
listeners can be started without a broad `docker ps` sweep on the hot path.

The network benchmark separates port publication into two metrics:

- `listener_visible_ms`: elapsed time until the host TCP listener accepts a
  loopback connection.
- `first_connect_success_ms`: elapsed time until the first HTTP request through
  the published port succeeds.

This split keeps listener registration latency visible even when guest service
readiness or target forwarding dominates the first successful request.

Use `conjet network repair` when port state looks stale after VM image changes,
daemon restarts, or Docker metadata repair.

## Claims

ConjetNet provides secure localhost Docker TCP/UDP publishing with visible port
state, conflict reporting, repair commands, guest capability handling, and a
SwiftNIO-class host listener path. Newer Conjet Core images also provide a
compiled guest helper foundation for binary-framed guest echo, metrics, and UDP
fast-path work.

Do not claim Conjet networking beats ReferenceRuntime or Colima unless
`conjet-bench network-gate` produces sufficient measured evidence for the
specific workload.
