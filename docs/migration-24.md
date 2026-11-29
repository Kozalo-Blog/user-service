Migration guide: service tokens and shared Telegram users (#24)
================================================================

What changed and why
--------------------

Until now, every call to user-service was anonymous. The service also had no idea that two Telegram bots see the same
user ids. When a second bot registered a user, it got a **second user record** for the same Telegram account, with
its own language, location and premium.

Now:

* **Telegram bots share users.** A user registered by one bot is the same user for every other bot. Other kinds of
  services (websites, applications) keep their own id spaces.
* **Every service authenticates itself** with a token sent in the `authorization: Bearer <token>` header (gRPC
  metadata or HTTP header). Only the SHA-256 hash of the token is stored on our side.
* **Only tenants can register services.** A tenant is listed in the server configuration and holds a tenant key.
  It uses the key to get tokens for its services.
* **`activateService`** links a user who is already known to another bot to your bot, so the user doesn't have to go
  through the registration again. The consent given to the first bot is recorded as inherited.
* **Per-service metrics** show how many calls each service makes. Calls without a token are counted as `anonymous`.

The transition is soft: until `AUTH_REQUIRED` is turned on, calls without a token still work (and show up as
`anonymous` on the dashboard). A **wrong** token is rejected right away.

Step 1. Get a token for your service
------------------------------------

Ask the owner of the tenant (for Kozalo's bots, that's kozalo) for the tenant key, or let them run this call for you.
The token is returned **once**: store it right away.

gRPC:

```shell
grpcurl -H "x-tenant-key: $TENANT_KEY" \
  -d '{"name": "LocPlaceBot", "kind": "SERVICE_TYPE_TELEGRAM_BOT"}' \
  user-service:8090 user_service.UserService/registerService
# {"token": "…"}
```

REST:

```shell
curl -X POST -H "X-Tenant-Key: $TENANT_KEY" -H "Content-Type: application/json" \
  -d '{"name": "LocPlaceBot", "type": "telegram-bot"}' \
  http://user-service:8080/api/rest/v1/service
```

* Service types (`kind` in gRPC, `type` in REST):

  | gRPC                               | REST                  |
  |------------------------------------|-----------------------|
  | `SERVICE_TYPE_TELEGRAM_BOT`        | `telegram-bot`        |
  | `SERVICE_TYPE_WEBSITE`             | `website`             |
  | `SERVICE_TYPE_APPLICATION_ANDROID` | `application-android` |
  | `SERVICE_TYPE_APPLICATION_IOS`     | `application-ios`     |
  | `SERVICE_TYPE_APPLICATION_DESKTOP` | `application-desktop` |
  | `SERVICE_TYPE_APPLICATION_BACKEND` | `application-backend` |

  `SERVICE_TYPE_TELEGRAM_CHANNEL` and `SERVICE_TYPE_APPLICATION` are deprecated: existing services of these types keep
  working, but `registerService` refuses to create new ones (`INVALID_ARGUMENT` / `400`). Only Telegram bots share
  users with each other; every other service has users of its own.
* A service that already exists but has no owner (every service registered before #24) is **claimed** by the
  tenant. Its id and users stay the same.
* Calling it again for your own service **rotates** the token: the old token stops working at once. Use this if the
  token has leaked.
* A service that belongs to another tenant can't be taken over (`PERMISSION_DENIED` / `403`).

Step 2. Store the token
-----------------------

Treat the token as a password. Keep it in a secret (an env variable from sops, a Docker secret, etc.). If you have to
keep it in your database, encrypt it, for example with pgcrypto:

```sql
INSERT INTO Secrets (name, value) VALUES ('user_service_token', pgp_sym_encrypt($1, $2));
SELECT pgp_sym_decrypt(value, $1) FROM Secrets WHERE name = 'user_service_token';
```

Step 3. Send the token with every call
--------------------------------------

Add `authorization: Bearer <token>` to every call except `registerService`.

Rust (tonic), with an interceptor:

```rust
let token: MetadataValue<_> = format!("Bearer {token}").parse()?;
let client = UserServiceClient::with_interceptor(channel, move |mut req: Request<()>| {
    req.metadata_mut().insert("authorization", token.clone());
    Ok(req)
});
```

Go (grpc-go), with per-RPC credentials or outgoing metadata:

```go
ctx = metadata.AppendToOutgoingContext(ctx, "authorization", "Bearer "+token)
```

REST: add the `Authorization: Bearer <token>` header.

Step 4. Look users up, then activate or register them
-----------------------------------------------------

With a token, `get` and `getMany` by external id return only the users **linked to your service**. A user who has
only talked to another bot is not found until you link them:

```text
get(external_id)  ── found ──────────────▶ use the user
       │
   NOT_FOUND
       ▼
activateService(external_id) ── found ───▶ the user is linked to your bot now, use them
       │
   NOT_FOUND (no Telegram bot knows this user)
       ▼
ask for the consent → register(user, consent_info)
```

* `activateService` needs the token even before `AUTH_REQUIRED` is on.
* `register` with a token ignores the `service` field: the service is taken from the token. If another bot already
  knows the user, `register` links them to your bot and returns `ALREADY_PRESENT` with the existing id instead of
  creating a duplicate. It needs `consent_info` unless the user is already linked to your bot.
* `activatePremium` is allowed only to the services of tenants with the `activate_premium` permission (see
  [Tenants](#for-operators-tenants)), and it needs the token right away.
* Lookups by the **internal** id (`by_external_id: false`) are not scoped: internal ids are the same everywhere.

REST equivalents:

| gRPC              | REST                                                |
|-------------------|-----------------------------------------------------|
| `get`             | `GET /api/rest/v1/user/external/{external_id}`      |
| `activateService` | `POST /api/rest/v1/user/external/{external_id}/activate` |
| `register`        | `POST /api/rest/v1/user/external`                   |
| `registerService` | `POST /api/rest/v1/service`                         |

Timeline
--------

1. user-service with #24 is deployed with `AUTH_REQUIRED=false`. Nothing breaks.
2. Each consumer gets its token and starts sending it (the issues are linked from #24). The `anonymous` share on the
   Consumers row of the Grafana dashboard drops to zero.
3. `AUTH_REQUIRED=true` is turned on: calls without a token are rejected with `UNAUTHENTICATED` / `401`.
4. The legacy code paths are removed (the unauthenticated `register` with the `service` field, unscoped external id
   lookups, the flag itself).

For operators: tenants
----------------------

Tenants are listed in the YAML file named by `TENANTS_FILE` (default `/config/tenants.yaml`, mounted from
`./config` in `docker-compose.yml`). The file stores hashes, not keys, so it isn't a secret:

```yaml
tenants:
  - id: kozalo
    key_sha256: "<sha256 of the key, hex>"
```

```shell
KEY=$(openssl rand -base64 32); echo "$KEY"; echo -n "$KEY" | sha256sum
```

Without the file, the service starts, but `registerService` rejects every call.

Some calls need a permission of the tenant, listed in its `permissions`:

| Permission         | Call              | Why                                              |
|--------------------|-------------------|--------------------------------------------------|
| `activate_premium` | `activatePremium` | the premium is shared by all the bots by design |

Such a call needs the token right away, even while `AUTH_REQUIRED` is off: `UNAUTHENTICATED` / `401` without it,
`PERMISSION_DENIED` / `403` if the tenant lacks the permission. A permission applies to every service of the tenant.
Changing the file needs a restart of the service.
