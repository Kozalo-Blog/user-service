user-service
============

[![CI Build](https://github.com/Kozalo-Blog/user-service/actions/workflows/ci-build.yaml/badge.svg?branch=main&event=push)](https://github.com/Kozalo-Blog/user-service/actions/workflows/ci-build.yaml)

This is a simple CRUD application written in Rust which is supposed to be a centralized storage of users' information
and options throughout the whole ecosystem of my projects (like Telegram bots in [kozalosev](https://github.com/kozalosev)'s
repositories).

Features
--------
* REST endpoints (using [axum](https://github.com/tokio-rs/axum));
* gRPC services (using [tonic](https://github.com/hyperium/tonic));
* Prometheus-like metrics, including the number of calls of every consumer;
* authentication of consumers by service tokens issued to tenants;
* Telegram bots share their users: a user of one bot is the same user for the others;
* [sqlx](https://github.com/launchbadge/sqlx) connection pool for PostgreSQL and macros to check queries statically at compile time. 

Technical stuff
---------------

### Requirements to run
* PostgreSQL;
* _\[optional]_ Docker (it makes the configuration a lot easier);
* a frontal proxy server with TLS support ([nginx-proxy](https://github.com/nginx-proxy/nginx-proxy), for example).

### Authentication
Every call carries the token of the calling service in the `authorization: Bearer <token>` header. Tokens are issued
by `registerService` to tenants listed in `config/tenants.yaml` (see `config/tenants.example.yaml`). While
`AUTH_REQUIRED` is off, calls without a token are still served.

See the [migration guide](docs/migration-24.md) for how a consumer gets and uses its token.

### How to rebuild .sqlx queries?
_(to build the application without a running RDBMS)_

```shell
cargo sqlx prepare -- --all-targets
```
