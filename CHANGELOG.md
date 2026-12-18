# Changelog
All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-18

### Added

- `RateLimiter` is now `Clone`. A clone shares its buckets with the limiter it was cloned from, so
  one quota can guard several mount points, such as an endpoint served at two router paths. The
  rest of the configuration is copied when the clone is made: a `with_*` method changes only the
  copy it is called on. `with_capacity` replaces the bucket store, so the copy it is called on
  gets buckets of its own and stops sharing.
- `client::Throttle` already cloned the same way, sharing its pacing state, and now documents it.

### Fixed

- A bucket whose burst is larger than its quota count is no longer restored to full after one idle
  window. Idle buckets expired after a single window, so a client that drained a large burst got
  the whole burst back every window instead of being held to the sustained rate. They are now kept
  until they would have refilled.
- Building a `RateLimiter` for a quota whose window is longer than a thousand years no longer
  panics.

## [0.0.2] - 2026-07-15

### Added

- `client` feature: `client::Throttle`, a `trillium-client` handler that paces outbound requests
  to stay under a per-origin `Quota`, sleeping until each request's turn rather than rejecting.
  Origin-scoped by default (overridable via `with_scope`); honors server `Retry-After` /
  exhausted `RateLimit` push-back by default (`without_server_signals` to disable).

## [0.0.1](https://github.com/trillium-rs/trillium-ratelimit/compare/v0.0.0...v0.0.1) - 2026-07-13

### Added

- unmap dual-stack ip addrs

### Other

- fmt
