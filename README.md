# snout-stack

The whole SnoutData stack on one machine with Docker Compose: a Postgres project with auth, a REST
and GraphQL data API, file storage, Realtime, functions, push and an AI gateway, behind one gateway
on one port. The
same servers SnoutData Cloud runs, in the same arrangement, holding one project.

Your application talks to it with [`@snoutdata/client`](https://github.com/snoutdata/snout-client):
point it at the gateway with the anon key.

| Service | What it is |
|---|---|
| `db` | Postgres 19 with pgvector, PostGIS, pg_cron, pg_net, pg_graphql, SnoutTime and the rest of the project image's extensions |
| `auth` | [snout-auth](https://github.com/snoutdata/snout-auth): sign-up, sign-in, sessions, MFA, Google, GitHub and SAML |
| `rest` | [PostgREST](https://postgrest.org): the REST API over your schema; GraphQL is a Postgres function it calls |
| `storage` | [snout-storage](https://github.com/snoutdata/snout-storage): buckets and files, authorised by your row-level security |
| `realtime` | [snout-realtime](https://github.com/snoutdata/snout-realtime): broadcast, presence and database changes |
| `functions` | [snout-functions](https://github.com/snoutdata/snout-functions): TypeScript on Deno's web platform, an isolate per function |
| `gateway` | this repository: the one public port, the key check, and the routing |
| `objects` | an S3 API over a folder on this machine, where storage keeps files ([versitygw](https://github.com/versity/versitygw)) |
| `images` | [snout-images](https://github.com/snoutdata/snout-images): image resizing for storage |
| `push` | [snout-push](https://github.com/snoutdata/snout-push): push notifications to iPhone, Android and the web, at `/push/v1` |
| `ai` | [snout-psyche](https://github.com/snoutdata/snout-psyche): an OpenAI-compatible AI gateway at `/ai/v1`, with your own provider keys |
| `metadata`, `setup`, `functions-deploy` | the shared servers' own small database, and two one-shot steps |

**Size (measured on a 2-core arm64 machine, 2026-10-14, default profiles):** about 170 MB of memory
idle and about 360 MB under a modest load, as `docker stats` counts it, so 1 GB of memory is
comfortable; 1.9 GB of disk for the images, a 670 MB download.

## Quickstart

You need Docker with the Compose plugin (2.24 or later).

```sh
git clone https://github.com/snoutdata/snout-stack && cd snout-stack
docker run --rm ghcr.io/snoutdata/snout-stack:0.1.15 init > .env
docker compose up -d --wait
```

`init` writes every key and password the stack needs into `.env`, made for this stack alone.
There is no example key anywhere: without `.env`, `docker compose up` stops and says which value
is missing. Keep `.env` out of version control and back it up with your data; it holds the keys
your clients were given.

`--wait` returns once the gateway's health says every service behind it answers. To ask it
yourself, with no key:

```sh
curl http://localhost:8000/health
# {"status":"ok","services":{"rest":"up","auth":"up","storage":"up","realtime":"up","functions":"up","push":"up","ai":"up"}}
```

It answers 503, naming the services that are down, until they are all up. Push and the AI gateway
are asked only when their profile is in `COMPOSE_PROFILES`.

The API is at `http://localhost:8000`. The two keys are in `.env`:

- `ANON_KEY` ships in your application. What it can reach is what your row-level security
  policies grant the `snout_app` and `snout_member` roles (`anon` and `authenticated` in a stack
  made before the current layout; see Layout).
- `SERVICE_ROLE_KEY` bypasses row-level security. Keep it on your servers.

```js
const client = createClient('http://localhost:8000', process.env.ANON_KEY)
```

| Path | Also served at | Service |
|---|---|---|
| `/v1/data/` | `/rest/v1/` | the data API |
| `/v1/graph` | `/graphql/v1` | GraphQL |
| `/v1/identity/` | `/auth/v1/` | auth |
| `/v1/files/` | `/storage/v1/` | storage |
| `/v1/live/` (and `/v1/live/signal` over HTTP) | `/realtime/v1/` (and `api/broadcast`) | Realtime |
| `/v1/fn/<name>` | `/functions/v1/<name>` | your functions |

The key goes in the `Snout-Key` header (or `apikey`, which is also accepted).

The database itself is on `127.0.0.1:5432`: database `<SNOUT_REF>`, user `<SNOUT_REF>_owner`,
password `POSTGRES_OWNER_PASSWORD`. The owner can do everything in its database, including
creating the extensions the image offers, and is not a superuser.

A first table, readable and writable by each signed-in user for their own rows only.
`snout_identity.user_id()` is the signed-in user's id (Layout, below, has the other helpers):

```sql
create table notes (
  id bigint generated always as identity primary key,
  owner uuid not null default snout_identity.user_id(),
  body text not null
);
alter table notes enable row level security;
create policy own_notes on notes for all to snout_member
  using (owner = snout_identity.user_id())
  with check (owner = snout_identity.user_id());
grant select, insert, update, delete on notes to snout_member;
```

Sign-ups wait for the user to confirm their email, and nobody can until mail is set up
(Configuration, below). To try sign-up and sign-in on this machine before that, add
`AUTH_MAILER_AUTOCONFIRM=true` to `.env` and run `docker compose up -d --wait` again. Leave it off
in production.

## Functions

A function is a folder: `functions/<name>/index.ts`, served at `/functions/v1/<name>`. Code shared
between functions goes in `functions/_shared/` and is imported by relative path. `npm:`, `jsr:`
and URL imports are resolved when you deploy, never on a request. `functions/hello` is an example.

```sh
docker compose run --rm functions-deploy     # after any change; the runtime picks it up at once
```

Every function gets `SNOUTDATA_URL`, `SNOUTDATA_ANON_KEY` and `SNOUTDATA_SERVICE_ROLE_KEY`. Your
own secrets go in `functions/.env` (`NAME=value` lines), which reach the functions as variables
and are never copied into a bundle. A call needs the anon or service key unless the function is
listed in `FUNCTIONS_NO_VERIFY_JWT` (a webhook's receiver).

The functions container sits on a network of its own with the gateway: a function reaches the
internet and this stack's API, and not the databases or the servers' admin ports.

## Containers

Your own Docker images, running all the time beside the project, each under
[gVisor](https://gvisor.dev) with its own memory and CPU limits and a network of its own:
`snout-containers`, in the `containers` profile (not on by default). It needs an engine on this
machine first: gVisor, a small runtime wrapper, a podman configuration and a rootless podman service,
which [snout-containers' README](https://github.com/snoutdata/snout-containers#the-engine) sets out
step by step. Then add `containers` to `COMPOSE_PROFILES`, set `SNOUT_CONTAINERS_RUNTIME_DIR` to that
user's runtime directory (`/run/user/<uid>`), and describe what to run in
`containers/manifests/<project>.json`:

```json
{
  "project": "local",
  "limits": { "memoryMb": 256, "cpuPercent": 50 },
  "containers": [
    { "name": "bridge", "image": "ghcr.io/you/bridge:1.0", "port": 8080, "hostPort": 46000,
      "env": { "DATABASE_URL": "postgres://…" } }
  ]
}
```

`containers/state/status.json` says how each one is, and `docker compose logs containers` why.
A container is stateless: anything it writes inside itself is lost on a restart, so it keeps what
matters in the database. Tested with rootless podman as the engine's user; on Docker the runner
needs that user's runtime directory mounted as shown in `compose.yaml`.

## AI gateway

[Psyche](https://docs.snoutdata.com/stack/psyche), in the `ai` profile (on by default): one
OpenAI-compatible endpoint at `<API_EXTERNAL_URL>/ai/v1` in front of the models you add, with your
own provider keys. Its providers, models, keys, budgets and request log are tables in the project's
database, in the `psyche` schema, which it migrates as it starts. It serves nothing until you add a
provider and a model through its admin API with the server key (`/ai/v1/admin/providers/<name>`,
`/ai/v1/admin/models/<name>`, `/ai/v1/admin/credentials/<name>`; the docs page has each body).

Who may call it: a Psyche key (`psy_…`, made at `/ai/v1/admin/keys`), the server key, or a
signed-in user's own token once the project has a hard budget for itself and one for every user.
The anon key alone calls nothing. By default it sends only to https addresses on the internet; set
`AI_EGRESS=private` for models on this machine or its network (an Ollama beside it).

## Configuration

Everything is in `.env`. `init` writes the secrets; the rest have defaults and can be added.

| Variable | Default | |
|---|---|---|
| `API_EXTERNAL_URL` | `http://localhost:8000` | Where clients reach the gateway: put your public `https://` address here |
| `SITE_URL` | `http://localhost:3000` | Your application, where a user lands after a sign-in or confirmation link |
| `API_BIND`, `API_PORT` | `0.0.0.0`, `8000` | Where the gateway is published |
| `DB_BIND`, `DB_PORT` | `127.0.0.1`, `5432` | Where Postgres is published |
| `SNOUT_POD_IMAGE` | `ghcr.io/snoutdata/snoutpod-postgres:19` | The database image |
| `COMPOSE_PROFILES` | `objects,images,push,ai` | Remove `objects` to keep files in your own S3; remove `images` to run without image resizing; remove `push` to run without push notifications; remove `ai` to run without the AI gateway; add `containers` to run your own images (Containers, above) |
| `AI_EGRESS` | `public` | Where the AI gateway may send: `public` (https on the internet) or `private`, which also reaches this machine and its network |
| `S3_ENDPOINT`, `S3_BUCKET`, `S3_REGION` | the bundled store, `stack`, `us-east-1` | Your own S3 (AWS, R2, ...), with `S3_ACCESS_KEY`, `S3_SECRET_KEY` and `S3_CREATE_BUCKET=false`; make the bucket first |
| `S3_FORCE_PATH_STYLE` | `true` | |
| `STORAGE_FILE_SIZE_LIMIT` | `52428800` | The largest upload, in bytes |
| `AUTH_MAILER_AUTOCONFIRM` | `false` | Sign-ups are confirmed without a mail. Until you set up mail, nobody can confirm one |
| `AUTH_ANONYMOUS_USERS_ENABLED` | `false` | Guest sign-in: `signInAnonymously()` signs in a user with no email or password, 30 per caller per hour |
| `SMTP_HOST`, `SMTP_PORT`, `SMTP_USER`, `SMTP_PASS`, `SMTP_ADMIN_EMAIL`, `SMTP_SENDER_NAME` | none, `587` | The mail server for confirmations, links and codes |
| `AUTH_DISABLE_SIGNUP` | `false` | Refuse new users (invites still work) |
| `AUTH_URI_ALLOW_LIST` | none | Other redirect targets, comma separated globs |
| `AUTH_JWT_EXP` | `3600` | Access token lifetime, in seconds |
| `GOOGLE_ENABLED`, `GOOGLE_CLIENT_ID`, `GOOGLE_SECRET` | off | Sign in with Google; the redirect URI is `<API_EXTERNAL_URL>/auth/v1/callback` |
| `GITHUB_ENABLED`, `GITHUB_CLIENT_ID`, `GITHUB_SECRET` | off | The same for GitHub |
| `SAML_ENABLED`, `SAML_PRIVATE_KEY` | off | SAML single sign-on (snout-auth's README) |
| `REST_SCHEMAS` | `public, graphql_public` (`init` writes `public,snout_graph`) | Schemas the data API serves |
| `REST_DB_USER`, `REST_ANON_ROLE`, `GRAPHQL_SCHEMA`, `AUTH_DB_NAMESPACE`, `AUTH_JWT_AUD`, `AUTH_JWT_DEFAULT_GROUP_NAME`, `AUTH_JWT_ADMIN_ROLES` | the old layout's names (`init` writes the new layout's) | The database's layout, with `REST_SCHEMAS`: change them only with the database (Layout, below) |
| `REST_DB_POOL` | `10` | The data API's connections |
| `FUNCTIONS_MEMORY_MB`, `FUNCTIONS_WALL_MS`, `FUNCTIONS_CPU_MS` | `256`, `60000`, `5000` | Each function's limits |
| `FUNCTIONS_NO_VERIFY_JWT` | none | Functions callable without a key, comma separated |
| `GATEWAY_CLIENT_ADDRESS_HEADER` | none | Behind a proxy, the header holding the caller's address (`x-real-ip`) |
| `DB_SHARED_BUFFERS`, `DB_WORK_MEM` | `128MB`, `4MB` | Postgres memory |
| `LOG_LEVEL` | `info` | |

Each server's own page lists the rest of its settings.

## Running it in production

- **TLS.** Put a TLS proxy in front of the gateway (Caddy, nginx, a load balancer), set
  `API_EXTERNAL_URL` to the `https://` address, `API_BIND=127.0.0.1` so only the proxy reaches
  the gateway, and `GATEWAY_CLIENT_ADDRESS_HEADER` to the header the proxy writes the caller's
  address into, so auth's per-caller limits see callers and not the proxy. Realtime needs the proxy
  to pass WebSocket upgrades.
- **Mail.** Set the `SMTP_*` values and leave `AUTH_MAILER_AUTOCONFIRM` off.
- **Backups.** The data is in four volumes: `db-data` (the project), `metadata-data-19`,
  `objects-data` (the files, unless they are in your own S3) and `functions-mount` (made again by
  `functions-deploy`). Back up `.env` with them. For the database, a dump while it runs:
  `docker compose exec db pg_dump -U snoutpod_admin -Fc <SNOUT_REF> > project.dump`.
- **Secrets.** `.env` is the only copy of the keys. Changing `JWT_SECRET` retires both keys and
  every session, so do it with new keys from `snout-stack init` and every client updated.
- **Upgrades.** Three commands, in the stack's folder:

  ```sh
  git pull
  docker compose pull
  docker compose up -d --wait
  ```

  `docker compose pull` is the step that is easy to miss. The database image is a moving tag
  (`:19`), and `up` never fetches a tag that is already on the machine, so without it the stack
  keeps the database image it was set up with, however many releases later. The servers bring
  their own schemas up to date when they start, and so does the database: each time it starts, it
  updates our own extensions (SnoutTime) in every database to the versions the image carries, with
  one line per update in `docker compose logs db`. Your data and every other extension stay as
  they are. **A Postgres major version is the exception:** a data directory opens only on the
  major that wrote it.
- **Exposure.** Only the gateway's port (and Postgres's, on this machine) is published. The
  servers' admin ports and the metadata database are reachable only inside the stack.

## Layout

A stack made by `init` from this release has our own names in its database: the roles
`snout_app`, `snout_member` and `snout_server` and the data API's login `snout_gate`; the schemas
`snout_identity` (auth, whose tables include `people` and `provider_links`), `snout_files`
(storage: `spaces` and `files`), `snout_live` (Realtime: `signals`, `listeners`, `signal()`),
`snout_graph` and `snout_ext`; and the policy helpers `snout_identity.user_id()`, `claims()`,
`access()` and `user_email()`. The roles' old names, `anon`, `authenticated` and `service_role`,
are kept as roles that inherit the new ones, so a token or a grant that names them still works;
write new grants and policies to the new names. `.env` names the layout in eight values
(Configuration, above), which `init` writes.

A stack made before keeps the old layout (`auth`, `storage`, `realtime`, `graphql_public`,
`extensions`, and `anon`, `authenticated`, `service_role`, `authenticator`) and keeps working: its
`.env` has none of the eight values, and the compose file's defaults are the old names. Upgrading
the images does not change the layout of a database that already exists. To move one to the new
layout, in the stack's folder:

1. Back up the database (`docker compose exec db pg_dump -U snoutpod_admin -Fc <SNOUT_REF> >
   project.dump`) and `.env`.
2. Stop everything but the database: `docker compose stop gateway auth rest storage realtime push
   functions`.
3. Rename it in place, in one transaction that changes nothing if anything is out of place:
   `docker compose exec -T db psql -U snoutpod_admin -d <SNOUT_REF> -1 -v ON_ERROR_STOP=1 <
   sql/rename.sql`. It renames the roles, schemas, tables and helpers above, rewrites your own
   functions, policies, views and cron jobs that name them, and keeps the old role names as
   inheriting roles. If anything still names an old one afterwards (a materialized view, say), it
   says what and changes nothing.
4. Add the eight values to `.env`: `REST_DB_USER=snout_gate`, `REST_ANON_ROLE=snout_app`,
   `REST_SCHEMAS=public,snout_graph`, `GRAPHQL_SCHEMA=snout_graph`,
   `AUTH_DB_NAMESPACE=snout_identity`, `AUTH_JWT_AUD=snout_member`,
   `AUTH_JWT_DEFAULT_GROUP_NAME=snout_member`, `AUTH_JWT_ADMIN_ROLES=snout_server`.
5. `docker compose up -d --wait`.

`setup` compares `.env` with the database on every `up` and stops with a sentence naming the values
to set when they disagree, so a half-done move never starts the data API or auth against names the
database does not have. Your keys, sessions and clients are unchanged.

## Moving a project here

A project moves with its database: restore a dump into `db` as the owner, copy its files into the
bucket under the same keys, and give your clients the new URL and keys (or keep the old ones by
setting `JWT_SECRET`, `ANON_KEY` and `SERVICE_ROLE_KEY` in `.env` to the old values before the
first `up`).

## The `snout-stack` binary

| Command | |
|---|---|
| `snout-stack init [--out <file>] [--force]` | Write a fresh `.env` (to standard output, or a file it will not overwrite without `--force`) |
| `snout-stack setup` | The one-shot that prepares the database and registers the project with storage and Realtime |
| `snout-stack gateway` | The front door |
| `snout-stack health [--url <url>]` | Ask a running gateway's `/health`; succeeds only when every service is up. The gateway's healthcheck in `compose.yaml` |
| `snout-stack functions [--source <dir>] [--out <dir>]` | Lay `functions/` out for the runtime and bundle each function |

## Changelog

Newest first. To take a release, follow Upgrades above: each server is pinned by version in
`compose.yaml`, and your `.env` and volumes stay as they are.

### 0.1.15, 2026-12-08: a health answer, and a first table in the Quickstart

One image moves: `snout-stack` 0.1.15. Contributed by sarvidamed, from a test of the Quickstart
by someone new to the stack.

- **`GET /health`.** The gateway answers it with no key: 200 when the data API, auth, storage,
  Realtime and functions all answer (and push and the AI gateway when their profiles are on), 503
  otherwise, naming each service `up` or `down`. Before, `/` and `/health` answered 404.
- **The gateway has a healthcheck**, `snout-stack health`, which asks that path. `docker compose
  up -d --wait` now returns when the stack answers; before, it returned when the containers had
  started.
- **The Quickstart** shows a first table with a row-level security policy on
  `snout_identity.user_id()`, and how to try sign-up before mail is set up
  (`AUTH_MAILER_AUTOCONFIRM=true`, for this machine only).

### 0.1.14, 2026-11-12: a stopped call says why in the functions log, and DNS fixes

Two images move: `snout-stack` 0.1.14 and snout-functions 0.2.12.
`snout-stack` itself is unchanged since 0.1.13; it moves so the release has its own tag.

- **snout-functions 0.2.12: a call the runtime stops says so.** A worker stopped at its memory
  limit, a request past its wall clock limit (one still waiting for its function to start
  included) and a response cut off at that limit each write a line `<ref>/<function>: <what>` to
  the `functions` service's log (`docker compose logs functions`), naming the limit. Before, a call
  answered 500 for one of these left no line.
- **snout-functions 0.2.12 also carries 0.2.11: DNS fixes.** The DNS library behind a function's
  `fetch` and `Deno.resolveDns` (hickory-proto 0.25.2) carries 0.26.2's fixes for
  RUSTSEC-2026-0487, 0489, 0490 and 0491: a decoded answer no longer reserves memory for as many
  records as its header claims, and three malformed zone-file and SVCB texts are errors instead of
  panics.

### 0.1.13, 2026-11-10: SQLite 3.54.1 in functions, and the AI gateway's internet levels and routes

Three images move: `snout-stack` 0.1.13, snout-functions 0.2.10 and snout-psyche 0.2.0.
`snout-stack` itself is unchanged since 0.1.12; it moves so the release has its own tag.

- **snout-functions 0.2.10: SQLite 3.54.1.** The SQLite a function opens (`node:sqlite`, Deno KV,
  `localStorage`, the Cache API) is 3.54.1, for CVE-2026-119375 (RUSTSEC-2026-0459): before 3.54.0,
  a database opened with a `-wal` file of another page size could return memory SQLite never cleared.
- **snout-psyche 0.2.0: each model has an internet level**, `none`, `provider` or `web`; a model
  you had keeps `provider`, what it did before. Routes take weights, constraints and the sorts
  `latency`, `throughput`, `weighted` and `balanced`, and a model can carry a quota. Anthropic's
  Messages API (`/ai/v1/messages`) and OpenAI's Responses API (`/ai/v1/responses`) are taken in
  and translated to chat for every provider, so Claude Code and Codex run on a gateway key.
- **snout-functions 0.2.10 also carries 0.2.9: `DENO_CERT` reaches a function's `fetch`.** A function's outgoing TLS
  trusted the public web roots alone, whatever the runtime's environment said, so a function could not
  call a server whose certificate your own CA signed. Set `DENO_CERT` in the `functions` service to a
  PEM file mounted into it, and every certificate in that file is trusted besides the public roots.
  Unset, nothing changes.

### 0.1.12, 2026-10-19: the AI gateway

Two images move: `snout-stack` 0.1.12, and snout-psyche 0.1.0 joins the stack.

- **The AI gateway at `/ai/v1`** (AI gateway, above), in the `ai` profile, on by default in a
  stack made from now on. The gateway passes it a Psyche key or a signed-in user's token as the
  Bearer token with no project key beside it, since that is all an OpenAI client sends, and
  Psyche checks the caller itself. `setup` makes its database role and schema when
  `PSYCHE_DB_PASSWORD` is set.

To take it in an existing stack, follow Upgrades above, then add a random `PSYCHE_DB_PASSWORD` to
`.env` (`openssl rand -base64 18`) and `ai` to `COMPOSE_PROFILES`, and run `docker compose up -d`.
Without them the stack runs as before.

### 0.1.11, 2026-10-17: a function stopped for its CPU limit says so

Two images move: `snout-stack` 0.1.11 and snout-functions 0.2.8. Nothing else in the stack changed
since 0.1.10; `snout-stack` moves only so the release has its own tag.

- **snout-functions 0.2.8: a loop that never yields is named when it is stopped.** A request whose
  function keeps the CPU past its limit is answered 500 "it reached its CPU limit". When the
  function never gave the event loop a turn, the runtime stopped it without writing a line, so
  `docker compose logs functions` said nothing about why. It now writes
  `[<ref>] <ref>/<function>: stopped for CPU, past <ms> ms for each request it was given`, the same
  line it already wrote when the CPU meter stopped a function.

To take it, follow Upgrades above. Your `.env`, volumes and functions stay as they are.

### 0.1.10, 2026-10-16: a function's log lines carry its project

Two images move: `snout-stack` 0.1.10 and snout-functions 0.2.7. Nothing else in the stack changed
since 0.1.9; `snout-stack` moves only so the release has its own tag.

- **snout-functions 0.2.7: each project's process writes its stderr to a pipe of its own.** The
  runtime reads it and writes each line on as `[<ref>] <line>`, where `<ref>` is your `SNOUT_REF`,
  taken from the runtime's own record of which project it gave that process and never from the
  line. A function that writes to `Deno.stderr` directly, past `console`, can no longer write a line
  that claims to be another project's. A process still waiting for a project tags its lines
  `[spare]`.
- **What changes for you:** lines in `docker compose logs functions` that come from a function now
  start with `[<ref>] `. The JSON `console` lines of 0.2.5 follow the tag unchanged. If something of
  yours reads those lines, take the tag off first.

To take it, follow Upgrades above. Your `.env`, volumes and functions stay as they are.

### 0.1.9, 2026-10-16: the server key reaches the superuser's tables

One image moves: `snout-stack` 0.1.9.

- **A table made as `snoutpod_admin` is readable with the server key.** The database gives the
  owner's new tables to the API roles, and nobody else's, so a table made with
  `docker compose exec db psql -U snoutpod_admin` answered "permission denied" even to
  `SERVICE_ROLE_KEY`. `setup` now gives the server role every privilege on what the superuser
  makes in `public`: by default from now on, and on the tables, views and sequences it has already
  made.
- **The app key is not opened to them.** A table the superuser makes reaches `ANON_KEY` and a
  signed-in user only through a grant you write, as before. A table the owner makes is unchanged.

To take it, follow Upgrades above. `setup` runs on every `docker compose up`, so an existing stack
gets the grants on its next start.

### 0.1.8, 2026-10-16: keys signed with the new role names

One image moves: `snout-stack` 0.1.8.

- **`init` signs the two keys with the new layout's role names.** `ANON_KEY` carries the role
  `snout_app` and `SERVICE_ROLE_KEY` the role `snout_server`, the roles a stack made by `init` has.
  0.1.7 and before signed them `anon` and `service_role`.
- **A key you already have keeps working.** The old names are kept as roles that inherit the new
  ones (Layout, above), so a key signed `anon` or `service_role` is run as before. Nothing in an
  existing `.env` changes, and no client needs a new key.

To take it, follow Upgrades above. Only a stack made with `init` from this release has keys with
the new names; an existing stack keeps the keys its `.env` holds.

### 0.1.7, 2026-10-15: push may act as a key's role

One image moves: `snout-stack` 0.1.7.

- **Push accepts a key with the old role names.** `setup` grants push's database role the alias
  roles (`anon`, `authenticated`, `service_role`) beside the new ones, so a key or token whose
  role claim still names one of them is run as that role instead of refused. 0.1.6 granted only
  the new roles in a new-layout database.
- **`sql/rename.sql` ends with the same grant** for every role that switches into a new role, so a
  stack moved to the new layout keeps accepting the old claims.

To take it, follow Upgrades above: `setup` runs on every `up` and grants it then.

### 0.1.6, 2026-10-15: our own names

Six images move: `snout-stack` 0.1.6, snout-auth 0.1.11, snout-storage 0.2.5, snout-realtime
0.1.11, snout-push 0.1.4 and snout-functions 0.2.6. (0.1.5 was never published.)

- **A new stack starts in the new layout** (Layout, above): `init` writes the eight layout values,
  and the database is made with the new role, schema, table and helper names, the old role names
  kept as roles that inherit the new ones.
- **The new paths beside the old.** The gateway serves `/v1/data`, `/v1/graph`, `/v1/identity`,
  `/v1/files`, `/v1/live` and `/v1/fn` as well as the old prefixes, and takes the key as
  `Snout-Key` or `apikey`. Auth, storage and Realtime answer the new route, field and claim names
  beside the old ones, and a session's token carries both claim sets.
- **Each server reads the database it finds.** Auth, storage, Realtime and push speak to a database
  in whichever layout it has, so an existing stack keeps working on the new images with its old
  layout until you move it with `sql/rename.sql`.
- **The servers' own migrations are written in the new names**, and a database in the old layout
  is given them in its own names. A database they migrated before is neither refused nor
  migrated again.

To take it, follow Upgrades above. Nothing about an existing stack's database changes until you
follow the steps under Layout.

### 2026-10-14: image resizing works

`compose.yaml` turns on storage's render routes (`ENABLE_IMAGE_TRANSFORMATION`). Without it the
`images` service ran and every `/storage/v1/render/image/...` request answered 404. No image
moves: `docker compose up -d` takes it.

### 2026-10-14: snout-containers 0.1.2, a running total of what each container sent

One server moves. Each container's `status.json` row also carries `totalSentBytes` and the `epoch`
it counts from, for a monthly count of your own, and a restarted runner no longer reports what the
firewall counted before it started as the last minute's.

### 2026-10-13: snout-containers 0.1.1, limits on what a container sends

One server moves. A container may open 20 connections a second (bursts of 200), hold 1,000 open and
send 2 MB a second on them, and may not open port 25; past a limit a connection is refused at once.
The limits are an nftables table in rootless podman's network namespace, so the machine needs
`nftables`; set `SNOUT_CONTAINERS_EGRESS=off` on an engine that is not rootless podman. Each
container's `status.json` row now says what it sent, opened and was refused in the last hour.

### 2026-10-13: snout-containers 0.1.0, your own images

A new, optional server; nothing else moves. `snout-containers` runs your own Docker images all the
time, each under gVisor with its own limits and network, from a JSON file per project. Add
`containers` to `COMPOSE_PROFILES` once this machine has its engine (Containers, above).

### 2026-10-13: snout-realtime 0.1.9, handlers and Socket.IO

One server moves; `snout-stack` itself is unchanged at 0.1.4.

- **Realtime handlers.** `select realtime.on('send', 'public.send_message(jsonb)', 'room:*')` makes
  a SQL function run when a client sends that event: as that user, under your row-level security,
  in one transaction, and what it returns is the reply (`channel.call()` in `@snoutdata/client`
  0.3.4). What it sends with `realtime.emit()` goes out only if it commits.
- **Socket.IO.** The official `socket.io-client` connects unmodified at
  `path: '/realtime/v1/socket.io/'`, over long-polling and websocket. Your server's listeners are
  the handlers, the ack is the return value, and a room is a Realtime topic.
- **`realtime.send()` as the project's owner.** The owner role is granted `realtime.messages` as
  the API roles are, so a broadcast from the owner's own SQL, triggers and jobs is delivered.

Nothing to do but pull: Realtime adds its handler table to the project database on its next
start. [Realtime](https://docs.snoutdata.com/stack/realtime) and
[Socket.IO](https://docs.snoutdata.com/stack/socketio) have the details.

### 2026-10-12: snout-realtime 0.1.6 and snout-functions 0.2.5

Two servers move; `snout-stack` itself is unchanged at 0.1.4.

- **snout-realtime 0.1.6.**
  - A channel joined without a `join_ref` is known by the join's `ref`, so `phx_close` and system
    messages carry it to a hand-written client.
  - A join whose `config.presence` leaves out `enabled` is sent `presence_state`.
  - A message on a channel the server closed is told why.
- **snout-functions 0.2.5.** What a function prints with `console.log` or `console.error` comes out
  as one JSON line naming the project and function, with the time and level, so
  `docker compose logs functions` says which function printed what. A line is cut at 4 KB, and a
  function printing faster than 50 lines a second (after a burst of 200) has the rest counted
  rather than written.

### 0.1.4, 2026-10-05: security fixes, and push

From a review of every server's code against a checklist of how each kind of server gets broken.
Update if you run an earlier version.

- **snout-auth 0.1.9.**
  - The token in a mailed confirmation, recovery, invite or magic link is keyed with your
    `JWT_SECRET`, so it can't be worked out from the six-digit code, and five wrong guesses spend
    a code through a link as well. Links mailed before the update stop working; the user asks
    for another.
  - A `redirect_to` holding a user name, a backslash or a control character is refused.
  - With `MAILER_AUTOCONFIRM` on, signing up again for an invited or unconfirmed address no
    longer signs in to that account without its password.
  - An address a sign-in provider has not verified never joins an existing account.
  - A SAML provider's users sign in only with an address in the domains registered for it.
- **snout-storage 0.2.3.**
  - A form field other than the file is limited to 1 MiB, and a form to 32 fields, so one upload
    can't exhaust the server's memory.
  - HTML is served as plain text, and SVG and XML with a policy that blocks script.
  - A signed download URL can't upload, and a signed upload URL can't download.
  - A copy is held to the destination bucket's allowed types.
- **snout-realtime 0.1.5.**
  - A connection that stops reading is closed after 30 seconds instead of queueing without end,
    and one that sends nothing for 60 seconds is closed.
  - Presence and message sizes are capped.
  - Presence on a private channel reaches only those your policies let read it.
- **snout-functions 0.2.4.** A function's CPU limit covers its whole run, and function code can't
  write files or follow links out of its folder.
- **The database image** (`snoutpod-postgres`): the extensions that run with elevated rights
  resolve every name from the system catalog only. An existing stack picks this up with the
  Upgrades steps.
- **Push notifications** (`snout-push` 0.1.2) are part of the stack, on by default;
  remove `push` from `COMPOSE_PROFILES` to run without it.

### 0.1.3, 2026-10-04

- snout-auth 0.1.6 (guest sign-in) and snout-realtime 0.1.4.

## Licence

[Apache License 2.0](./LICENSE). Security reports: [SECURITY.md](./SECURITY.md).
