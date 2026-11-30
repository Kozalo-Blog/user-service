# CLAUDE.md

This file contains guidance for Claude Code when working in this repository.

## Project Overview

This is a user management microservice built in Rust that exposes both REST (Axum) and gRPC (Tonic) interfaces. The service handles user creation, retrieval, updates, and consent management with PostgreSQL as the backing store.

## Development Commands

```bash
# Build and run
cargo build
cargo run

# Testing
cargo test
cargo test -- --nocapture  # with output
cargo test test_name       # specific test

# Code quality
cargo check
cargo fmt
cargo clippy

# SQLx offline compilation
cargo sqlx prepare -- --all-targets   # the tests use query! macros too
```

## Architecture

### Dual-Server Setup

The service runs two servers concurrently:
- **REST API** (Axum): Port 8080 - HTTP/JSON interface at `/api/rest/v1/*`
- **gRPC API** (Tonic): Port 8090 - Protocol buffer interface

See `src/main.rs` for concurrent server startup.

### Module Organization

```
src/
├── main.rs           - Server initialization and startup
├── env.rs            - Environment variable utilities
├── auth.rs           - Service tokens: generation, hashing, authentication
├── tenants.rs        - Tenants allowed to register services (YAML file)
├── metrics.rs        - Per-consumer Prometheus counters
├── context.rs        - AppContext shared by both servers (auth config, tenants, metrics)
├── usecases.rs       - Flows shared by REST and gRPC (register user/service, activate service)
├── observability.rs  - Distributed tracing setup
├── dto/              - Data transfer objects and domain models
├── repo/             - Repository pattern (database abstraction)
│   ├── users.rs      - Users trait and PostgreSQL implementation
│   └── services.rs   - Services trait and PostgreSQL implementation
├── rest/             - REST API handlers and error handling
│   ├── service.rs    - Axum route handlers
│   ├── auth.rs       - Middleware that authenticates the caller and counts the request
│   └── error.rs      - RestErrorExt extension trait
└── grpc/             - gRPC API handlers
    ├── server.rs     - Tonic service implementation
    └── error.rs      - gRPC Status conversion utilities
```

### Repository Pattern

Database operations use trait-based abstraction:
- `Users` and `Services` traits define repository interfaces
- `UsersPostgres` and `ServicesPostgres` implement PostgreSQL-specific logic
- SQLx with compile-time query verification via `query_as!` macro
- Enables dependency injection and testing without database

### Proto Definitions

Protocol buffers managed as git submodule:
- Source: https://github.com/Kozalo-Blog/protos
- Build: `build.rs` compiles protos using `tonic-build`
- Update: `git submodule update --remote proto`

### Authentication and id spaces

See `docs/migration-24.md` for the consumer side.
- Each call carries `authorization: Bearer <token>`. `auth::authenticate` resolves it into a `ServiceIdentity`,
  or `None` for a call without a token while `AUTH_REQUIRED` is off.
- gRPC handlers call `self.authenticate()` and wrap the result in `self.observe()`. REST uses the `authenticate_layer` middleware.
- Tokens are issued by `registerService` to tenants from `TENANTS_FILE`. Only SHA-256 hashes are stored.
- Privileged calls check a tenant permission (`tenants::Permission`) with `AppContext::authorize`, which also requires
  the token regardless of `AUTH_REQUIRED`. `activatePremium` needs `activate_premium`.
- Telegram bots share one external-id space (`shares_telegram_ids` in `repo/users.rs`). Other service types have per-service spaces.
- Legacy paths for unauthenticated callers are marked with `TODO(#31)`.

## Configuration

Environment variables (see `.env.example`):

```bash
# Database
DATABASE_URL=postgres://userservice:us4pwd@localhost:5432/userservicedb
DATABASE_MAX_CONNECTIONS=10

# Logging
RUST_LOG=info,user_service=debug

# OpenTelemetry (optional)
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317

# Authentication
AUTH_REQUIRED=false                  # reject calls without a service token
TENANTS_FILE=/config/tenants.yaml    # tenants allowed to register services
```

## Database

### Migrations

```bash
sqlx migrate add <name>  # Create migration
sqlx migrate run         # Apply migrations
```

### Offline Compilation

For CI/CD builds without database:
1. Run `cargo sqlx prepare -- --lib` with valid DATABASE_URL
2. Commit generated `.sqlx/` directory
3. Build with `SQLX_OFFLINE=true`

## Observability

### Distributed Tracing

OpenTelemetry instrumentation with OTLP export:
- Automatic span creation via `#[tracing::instrument]` attributes
- Structured logging with `tracing::*!` macros
- Trace context propagation across REST/gRPC boundaries
- Console output + OTLP export to Grafana/Jaeger

Configuration in `src/observability.rs`:
- Service name from `CARGO_PKG_NAME`
- EnvFilter applied first for efficiency
- Global tracer provider for automatic context propagation

### Metrics

- **Autometrics**: Function-level metrics at `/metrics`
- **Prometheus**: Custom metrics via `axum-prometheus`
- **Consumers**: `user_service_consumer_requests_total{service,tenant,interface,method,code}` and
  `user_service_auth_failures_total{interface,reason}` in `src/metrics.rs`
- **Tracing**: Request-level distributed traces

## Error Handling

Extension traits for idiomatic error handling:
- `RestErrorExt` in `src/rest/error.rs`: `.log_route_error()`, `.log_route_warn()`
- `IntoStatusExt` in `src/grpc/error.rs`: `.into_status()`, `.into_invalid_argument()`

Replaces verbose `.map_err()` blocks with single-line calls.

## Code Style

- **A file reads from its public surface downwards.** Constants and statics first, then the types,
  then the functions; within each group, what callers use comes before what only this file uses.
  Private helpers (a small constructor, a conversion, a one-line wrapper around a library call) go
  at the end of the file, before the `#[cfg(test)]` items. In a test file, the tests come first and
  their helpers after them.

  ```rust
  // ✅ src/grpc/server.rs
  pub struct GrpcServer<U, S> { … }          // what the rest of the service sees
  impl<U: Users, S: Services> GrpcServer<U, S> { … }
  impl<U, S> UserService for GrpcServer<U, S> { … }
  fn authorization_status(…) -> Status { … } // helpers of the handlers
  ```

  Not a rule to follow off a cliff: a type that only makes sense next to its user stays next to it.
  The point is that someone opening the file meets what it is for before how it manages.

- **A log message is a constant; the values are fields.** Use `tracing::{debug,info,warn,error}!`
  and keep the message text free of interpolated values, so that repeated events group together in
  the log database. Messages are lower-case and have no trailing dots. Pass the error as
  `error = %e`. Don't repeat what the span already carries: the fields of an instrumented function
  are printed with every line anyway. Use `%value` for `Display` and `?value` for `Debug`.

  ```rust
  // ❌ the values are baked into the text, the message is unique every time
  tracing::warn!("couldn't link user {user_id} to service {service_id}: {e}");

  // ✅ constant message, values as fields (service_id comes from the span)
  tracing::warn!(error = %e, user_id, "couldn't link the user to the service");
  ```

- **A comment describes the code, never the change.** Write comments in short, plain English: what
  the code does, and why if that isn't obvious. Never mention a change, a diff, an issue number or
  the previous version, and leave no comment behind for removed code. All of that belongs in the
  commit message. When nothing non-obvious is left to say, write no comment at all.

  The one exception is a `TODO(#N)` marker on code that an open issue is going to remove or change,
  so that the issue's work is easy to find (`TODO(#31)` marks the legacy paths for anonymous callers).

- **Prefer domain-type wrappers over raw primitives** for ids, names, keys and other long-living,
  meaningful values (#34, with the `domain_types` crates of DickGrowerBot). Until then, keep the
  primitives and name the parameters so that two of the same type can't be confused at a call site.

- **ALWAYS** break a function signature onto one parameter per line when the single-line signature
  reaches **120+ characters**. Put the opening `(` at the end of the `fn` line, each parameter on
  its own line with a trailing comma, and the closing `)` plus return type on their own line
  (rustfmt block style); keep any `where` clause after the `)`:

  ```rust
  // ❌ too long on one line
  pub async fn authenticate<S: Services>(services: &S, config: AuthConfig, header: Option<&str>) -> Result<Option<ServiceIdentity>, AuthError> {

  // ✅ one parameter per line
  pub async fn authenticate<S: Services>(
      services: &S,
      config: AuthConfig,
      header: Option<&str>,
  ) -> Result<Option<ServiceIdentity>, AuthError> {
  ```

  Signatures under 120 characters may stay on a single line.

- **Avoid long, complex one-line expressions.** Break a method/`await` chain across lines at the
  dots, and don't inline a call inside an assertion: assign its result to a variable first, then
  assert on the variable. A trailing `.await.expect(...)` may stay together on one continuation line.

  ```rust
  // ❌ long chain inlined in the assertion
  assert_eq!(services.register(&legacy, "kozalo", &first_hash).await?, ServiceRegistrationStatus::Claimed);

  // ✅ split by dots, bind, then assert
  let status = services.register(&legacy, "kozalo", &first_hash).await?;
  assert_eq!(status, ServiceRegistrationStatus::Claimed);
  ```

- **Prefer functional-style constructs** (iterators, `partition`/`chain`/`fold`) over imperative
  loops and mutable accumulators, as long as it doesn't harm performance significantly.

- **Prefer combinators over `match` on `Result`/`Option`** when there are only two outcomes and
  you don't need `return`, extra conditions, or other special control flow. Use `map` / `map_err` /
  `and_then` / `transpose` / `unwrap_or_default` for the values and `inspect` / `inspect_err` for
  side effects (like logging) instead of spelling out `Ok`/`Err` (or `Some`/`None`) arms.

  **A diverging branch is not a reason to reach for `match`**: `let … else` covers it, and the
  handling goes in the `else`. Where the error's text is worth more than the shape, bind it with a
  `match` instead, since `let … else` binds nothing in the `else`. A `match` is still the right
  tool for guards (`Err(e) if …`) or more than two outcomes.

- Prefer `env::get_value_or_default()` for optional environment variables.
- Use `#[tracing::instrument]` for automatic span creation.
- Keep functions focused and single-purpose.
