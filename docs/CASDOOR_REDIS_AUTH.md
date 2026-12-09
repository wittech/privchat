# Casdoor mobile Redis authentication

`account.mode = "CASDOOR_REDIS"` accepts access tokens issued through Casdoor's
mobile login endpoints. It does not accept ordinary OIDC tokens or IM refresh
tokens as client access credentials. PLATFORM and OIDC remain separate modes.

```toml
[account]
mode = "CASDOOR_REDIS"
user_table = "public.user"

[account.directory]
database_url_env = "CASDOOR_DATABASE_URL"
organization = "organization_hn"

[account.casdoor_redis]
url_env = "CASDOOR_AUTH_REDIS_URL"
organization = "organization_hn"
client_id = "your-mobile-application-client-id"
additional_client_ids = ["your-website-application-client-id"]
recheck_interval_seconds = 30
```

Set `CASDOOR_AUTH_REDIS_URL=redis://:URL_ENCODED_PASSWORD@HOST:PORT/DB` in
the Compose `.env`. This must identify the Redis database used by Casdoor's
`redisEndpoint`. This separate pool does not replace `[cache.redis]`.
Casdoor must have `mobileAccessRedisEnabled=true` enabled in its deployed build.
Only Casdoor writes the mobile access records; Privchat reads them.

## Deployment

1. Build the changed Privchat image. Apply migration 008 to the Privchat database
   through the existing `privchat migrate` command. Do not run this on Casdoor's database.
2. Recreate Privchat with `docker compose up -d --force-recreate privchat`.
3. Each mobile client uses its established lowercase hyphenated UUID v4 device ID.
   A website generates a new lowercase hyphenated UUID v4 for each login session,
   stores it with that session's token, and does not use a permanent browser ID.
   Pass the same value to Casdoor login as `deviceId` and IM
   `AuthorizationRequest.device_info.device_id`; send `deviceType: "web"` to
   Casdoor and `device_info.app_id: "web"` to Privchat.
4. Use the Casdoor mobile access token as IM `auth_token` and as the Bearer token
   for HTTP routes already using the unified upload authenticator.
5. Refresh and logout through Casdoor. After refresh, update HTTP Bearer tokens
   and reconnect IM using the new access token and the same session device ID.
   No IM token exchange is needed.

For a website application with its own Client ID, configure both IDs above and
allow the website ID in Casdoor's `mobileAuthApplications`. This deployment uses
mobile `b57b8f375cb55c5498423212be543d0f` and website
`999755a762e24190fb4a87660115fdff` in `config.toml`.

Missing, expired or unavailable Redis records cause authentication to fail.
Records are restricted to the configured organization/application and mapped
through the existing split directory. Account status and local device state
continue to apply. A new Casdoor session binds a local device version once;
repeated HTTP requests, reconnects and access-token refreshes reuse that version.
Local revocation of a bound session is not undone by another request with it.
The session-binding table must be retained across restarts; do not truncate it
while external sessions can still be used.

Connected IM sessions are checked in batches with at most 32 concurrent checks.
Only token hashes are retained in claims. Failed rechecks remove authentication
and close the connection. The configured interval is not a strict maximum
revocation latency: database/Redis latency and batch processing add delay.
Existing directory synchronization remains enabled independently.

This mode replaces client access-token verification for the instance. It does
not enable simultaneous OIDC token acceptance or change service-key protected
administrative endpoints. Existing upload capability tokens retain their own
expiry and purpose rules; they are not the Casdoor Bearer token.

## Validation required before rollout

Run `cargo check --locked --bin privchat` and
`cargo test --locked --lib auth::casdoor_redis::tests` in the configured build
environment. Use the project's SQLx offline metadata as usual.
Then validate login, HTTP file access, refresh/reconnect, logout/disconnect,
device revocation and directory synchronization in a staging deployment.
Syntax parsing alone is not a Rust type check or an end-to-end validation.
