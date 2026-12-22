# Deployment

The project is deployed to [Render](https://render.com/) using container images built from the [Dockerfile](/Dockerfile). Database schema changes are managed through [Supabase](https://supabase.com/) migrations and applied before the application is rolled out.

## Philosophy

- **Declarative infrastructure**: Services, environment variables, and runtime dependencies are described in version-controlled configuration rather than configured by hand in hosting dashboards.
- **Reproducible builds**: The web bundle is built with the same pinned toolchain as CI and local development (see [docs/development](/docs/development/README.md)), and the image's base is pinned by digest, minimizing "works on my machine" drift between CI and production.
- **Immutable artifacts**: Each time the image is built, it is pushed to a registry and referenced by tag. Promotion between environments happens by retagging or referencing an existing image, not by rebuilding.
- **Migrations before deploys**: Database migrations run as part of the deployment process and must succeed before the new application version is triggered to start. Migrations are assumed to be backward-compatible; if a deploy fails after migrations have already run, the database may be ahead of the running code. Database rollback is not handled by this pipeline.
- **Expand/contract migrations**: Because the old code keeps running against the migrated schema until the rollout completes, each release's migrations must be expand-only: add tables and columns (nullable or with defaults), and never drop, rename, or retype a column in the same release that stops using it. Destructive "contract" changes ship in a later release once no deployed code depends on the old shape.

## Environments

### Development

Every successful change on `main` produces a new development image and deploys it automatically to the development environment; when several land at once, only the newest deploys. Manual deployments from feature branches are a single step for testing changes before merging: run the **Deploy dev** workflow and pick a branch (or type any ref) — the image is built, pushed, migrated, deployed, and promoted in one run.

### Production

Production releases are created by making a GitHub release, which produces a version tag. That tagged image is deployed manually through a workflow, then promoted to the stable production tag so the Render blueprint continues to reference a single, predictable image tag.

## Pipeline responsibilities

- **Build image**: compile the release web bundle, wrap it in a distroless container image with Podman, and push the result to the container registry. A pull request that changes the Dockerfile builds the image without pushing it.
- **Verify image**: fail fast if the target image tag does not exist in the registry, before any migration runs.
- **Migrate**: apply pending Supabase schema changes to the target environment.
- **Configure**: synchronize environment variables from GitHub to the target Render service.
- **Deploy**: trigger a Render deployment with the image URL, wait for the rollout to reach the live state, and only then retag the image as the environment's stable tag.

To build the image without the pipeline, bundle the app into the `target/` the Dockerfile copies from, on Linux with a glibc no newer than the base image's 2.41, then build it from the repository root (Docker takes the same arguments):

```bash
CARGO_TARGET_DIR=target dx bundle --package web --platform web --release
podman build .
```

## Rollbacks

To roll back an environment to an older image, run **Deploy dev** (with the old ref) or **Deploy prd** (with the old tag) and uncheck `run_migrations`. The deploy then skips the database entirely and only re-points Render at the older image. This is safe because migrations are expand-only: the newer schema remains compatible with the older code.

## Observability

The server exports OpenTelemetry traces over OTLP (HTTP/protobuf) to Grafana Cloud, enabled by the presence of `OTEL_EXPORTER_OTLP_ENDPOINT`. See [render.yaml](/render.yaml) for relevant variables.

## Required configuration

Configured by hand in the GitHub environment matching the deploy target.

### Secrets

| Variable | Description |
|---|---|
| `BASIC_AUTH_PASSWORD` | HTTP basic auth password, synced to non-production environments only |
| `BASIC_AUTH_USERNAME` | HTTP basic auth username, synced to non-production environments only |
| `DATABASE_URL` | Postgres connection string synced to the Render service |
| `OAUTH_GITHUB_CLIENT_SECRET` | A client secret of this environment's GitHub App (see [GitHub sign-in](#github-sign-in)), synced to the Render service |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | OpenTelemetry OTLP HTTP endpoint synced to the Render service |
| `OTEL_EXPORTER_OTLP_HEADERS` | OpenTelemetry exporter authentication headers synced to the Render service |
| `RENDER_API_KEY` | Render API authentication for syncing environment variables |
| `RENDER_DEPLOY_HOOK` | Render deploy hook URL for triggering deployments |
| `RENDER_SERVICE_ID` | Render service identifier used when syncing environment variables |
| `SUPABASE_ACCESS_TOKEN` | Supabase CLI authentication for linking and pushing migrations |

### Variables

| Variable | Description |
|---|---|
| `OAUTH_GITHUB_CLIENT_ID` | Client ID of this environment's GitHub App, synced to the Render service |
| `SUPABASE_PROJECT_ID` | Supabase project reference used when linking |

### GitHub sign-in

Each deployed environment signs in through its own GitHub App:

| App | Callback URL | Credentials live in |
|---|---|---|
| dev | `<dev origin>/login/github/callback` | the `dev` GitHub environment |
| prd | `<prd origin>/login/github/callback` | the `prd` GitHub environment only |

Local development signs in through an OAuth App instead, whose loopback callback accepts any port (see [docs/database](/docs/database/README.md#github-sign-in-credentials)).

Create each app under the `buffbirb` organization, not a personal account: **buffbirb → Settings → Developer settings → GitHub Apps**. GitHub's approval screen names the app's owner. Set it up with:

- **Any account** under **Where can this GitHub App be installed?**: only members of the organization can authorize a private app;
- the callback URL above, with wildcard matching disabled, and **Request user authorization (OAuth) during installation** unchecked;
- no repository, organization, or account permissions (reading the public profile needs none);
- the webhook disabled;
- no installation: the app is never installed anywhere, users only authorize it.

Then generate a client secret and add the client ID as the `OAUTH_GITHUB_CLIENT_ID` variable and the secret as the `OAUTH_GITHUB_CLIENT_SECRET` secret to the matching GitHub environment. The server refuses to start when either is unset or empty, and the deploy's sync step fails on an empty value, so create both before merging a change that needs them.

Add them to the **environment** only, never to the repository: a missing environment variable or secret silently falls back to the repository's one of the same name, which would hand one environment the other's credentials.

## Optional configuration

| Variable | Description |
|---|---|
| `PUBLIC_BASE_URL` | Pins the origin (`https://host[:port]`, no path) that server-rendered share links and the sign-in callback URL are built on. Unset on Render, where the proxy preserves `Host` and sets `X-Forwarded-Proto`; set it only where those headers cannot be trusted, such as behind a proxy chain that rewrites them. A value that is not a bare origin is logged and ignored. |
