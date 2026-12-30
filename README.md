# GitLab Runner Orchestrator for Hetzner Cloud

Automatic provisioning of Hetzner Cloud servers as GitLab CI runners - **pay only when you need it**.

## Features

- **Automatic server creation** when pipelines are pending/running
- **Cost-optimized deletion** - server is deleted 5 minutes before the next billing cycle
- **Polls all projects** - one runner for the entire GitLab instance
- **State persistence** - survives restarts without data loss
- **CSV logging** - documents all server starts/stops with reason and duration
- **Rotating log files** - daily rotation
- **Optional persistent cache volume** - the GitLab Runner cache survives server re-creation, with automatic expiry
- **Optional static IPv4 address** - every runner server has the same public IPv4, e.g. for firewall rules
- **Optional firewall** - a Hetzner Firewall is applied to every runner server at creation

## Architecture

```mermaid
flowchart TB
    subgraph main [Main Loop]
        Poll[Polling Loop]
        Poll --> FetchProjects[GitLab: Fetch all projects]
        FetchProjects --> CheckPipelines[Per project: Pending/Running pipelines?]
        CheckPipelines -->|Yes + No server| LogStart[CSV: Log reason]
        LogStart --> CreateServer[Hetzner: Create server]
        CheckPipelines -->|No everywhere + Server exists| CheckDelete[Check delete logic]
        CheckDelete -->|Conditions met| LogStop[CSV: Log usage]
        LogStop --> DeleteServer[Hetzner: Delete server]
    end

    subgraph config [Config]
        ConfigToml[config/config.toml]
        RunnerToml[config/runner.toml]
    end

    subgraph logs [Logging]
        CSV[logs/runner_usage.csv]
        LogFile[logs/orchestrator.log]
    end

    ConfigToml --> main
    RunnerToml --> CreateServer
    main --> CSV
    main --> LogFile
```

## Quick Start

### 1. Build the binary

```bash
cargo build --release
```

### 2. Create configuration

On first start, `config/config.example.toml` is automatically created. Copy and customize it:

```bash
cp config/config.example.toml config/config.toml
# Edit config/config.toml with your API keys
```

### 3. Create runner configuration

Create `config/runner.toml` with your GitLab Runner configuration.
You can register the GitLab Runner with the following command:

```bash
docker run -it -v /var/run/docker.sock:/var/run/docker.sock -v ./config:/etc/gitlab-runner gitlab/gitlab-runner:latest register --url https://gitlab.example.com --token YOUR_TOKEN
```

**IMPORTANT:**
Under `[runners.docker]` there is a `pull_policy` setting.
Set it to:

```toml
pull_policy = ["if-not-present"]
```

Otherwise the runner will do too many `docker image pull` requests and your IP will be banned!

### 4. Start

```bash
cargo run --release
# or
./target/release/hetzner_gitlab_runner
```

## Configuration

### config/config.toml

```toml
[gitlab]
url = "https://gitlab.example.com"
token = "glpat-xxxxxxxxxxxxxxxxxxxx"  # read_api scope
# tag_filter = ["hetzner"]           # optional: only react to jobs with these tags
# project_refresh_minutes = 10       # how often the project list is refreshed

[hetzner]
token = "xxxxxxxxxxxxxxxxxxxxxxxx"
server_type = "ccx23"      # AMD dedicated CPU
location = "nbg1"          # Nuremberg
image = "ubuntu-24.04"
ssh_key_name = "my-ssh-key"
# volume_id = 12345678     # optional: persistent cache volume (see below)
# primary_ipv4_id = 87654321  # optional: static IPv4 address (see below)
# firewall_id = 1234567    # optional, recommended: firewall for the runner (see below)

[runner]
name = "flexi-runner"
min_lifetime_minutes = 20  # Minimum runtime
poll_interval_seconds = 30  # 10-300
# cache_expiry_days = 30    # cache entries are deleted this long after their last write
```

## Persistent cache volume

By default, the GitLab Runner cache lives on the server's local disk and is lost every time the
server is deleted. Optionally, a [Hetzner Volume](https://docs.hetzner.com/cloud/volumes/overview)
can hold the cache instead. It is attached to every new runner server and keeps the cache
between servers. Docker's data-root (images, containers) stays on the local disk.

### 1. Create the volume (once)

Create the volume in the **same location** as `hetzner.location`. Leave it **unattached** and
format it as **ext4**, either in the Hetzner Cloud Console or with the `hcloud` CLI:

```bash
hcloud volume create --name runner-cache --size 50 --location nbg1 --format ext4
```

The orchestrator never formats the volume; it only mounts it.

### 2. Configure the orchestrator

Put the volume's ID in `config/config.toml`:

```toml
[hetzner]
volume_id = 12345678

[runner]
cache_expiry_days = 30  # optional, default 30
```

On startup, the orchestrator checks that the volume exists and is in `hetzner.location`, and
exits with an error if not. It logs a warning if the volume is attached to another server.

### 3. Configure the runner

In `config/runner.toml`, point the cache at the volume. cloud-init mounts it at `/mnt/cache` on
the server:

```toml
[runners.docker]
  cache_dir = "/cache"
  volumes = ["/mnt/cache:/cache"]
```

Remove any `[runners.cache]` section (e.g. S3), so the runner uses the local cache directory.

### Notes

- **One volume = one runner at a time.** A Hetzner Volume can only be attached to one server. If it
  is attached elsewhere, server creation fails until it is detached.
- **Expiry is based on the last write (mtime)**, matching S3 lifecycle semantics: a cache entry
  is deleted `cache_expiry_days` after it was last written, even if jobs still read it. Empty
  directories are removed afterwards. Expiry runs on every server boot (before the runner
  starts) and daily via `/etc/cron.daily`.
- If the volume can't be mounted, an error is logged to the server console, and the runner still
  starts without a persistent cache.
- Deleting the server doesn't delete the volume: Hetzner detaches it automatically.

## Static IPv4 address

By default, every new runner server gets a random public IPv4. Optionally, a
[Hetzner Primary IP](https://docs.hetzner.com/cloud/servers/primary-ips/overview) can be assigned
to every runner server instead, so the address stays the same. Firewalls of other servers can then
allow access (e.g. SSH for deployments) from only that address.

### 1. Create the Primary IP (once)

Create the Primary IP in the **same Hetzner project** as the runner and in the **same location** as
`hetzner.location`. Leave it **unassigned** and **auto-delete off** (the default), either in the
Hetzner Cloud Console or with the `hcloud` CLI:

```bash
hcloud primary-ip create --name gitlab-runner --type ipv4 --location nbg1
```

The orchestrator never creates, changes or deletes the Primary IP; it only assigns it to new servers.

### 2. Configure the orchestrator

Put the Primary IP's ID in `config/config.toml`:

```toml
[hetzner]
primary_ipv4_id = 87654321
```

On startup, the orchestrator checks that the Primary IP exists, is an IPv4, is in
`hetzner.location` and has auto-delete off, and exits with an error if not. It logs a warning if
the Primary IP is assigned to something other than the current runner. It also logs the IP address,
so you can copy it into your firewall rules.

If a runner server is already running without the Primary IP, it is left as it is. The Primary IP
takes effect with the next server.

### Notes

- **One Primary IP = one runner at a time.** If it is still assigned (e.g. while the old server is
  being deleted), server creation fails and is retried on the next poll. The orchestrator never
  falls back to a random IPv4.
- **It is billed even while no server exists**, until you delete the Primary IP.
- **Only IPv4 is fixed.** The IPv6 address still changes with each server, so connections to other
  servers must use IPv4 for the firewall rule to match.
- Deleting the server doesn't delete the Primary IP: Hetzner unassigns it automatically.

## Firewall

By default, runner servers are created **without a firewall**, so SSH and any port published by a CI
job are reachable from the whole internet. Optionally, a
[Hetzner Firewall](https://docs.hetzner.com/cloud/firewalls/overview) can be applied to every runner
server at creation. This is recommended, especially together with a
[static IPv4 address](#static-ipv4-address) that other servers trust.

### 1. Create the firewall (once)

Create the firewall in the **same Hetzner project** as the runner, either in the Hetzner Cloud
Console or with the `hcloud` CLI:

```bash
hcloud firewall create --name gitlab-runner
```

Without any rules, it blocks all inbound and allows all outbound traffic. This is all the runner
needs, as it only makes outgoing connections. To access the runner via SSH yourself, allow only your
own IP address:

```bash
hcloud firewall add-rule gitlab-runner --direction in --protocol tcp --port 22 --source-ips <your-ip>/32
```

The orchestrator never creates, changes or deletes the firewall; it only applies it to new servers.

### 2. Configure the orchestrator

Put the firewall's ID in `config/config.toml`:

```toml
[hetzner]
firewall_id = 1234567
```

On startup, the orchestrator checks that the firewall exists, and exits with an error if not. It
also logs the number of inbound and outbound rules.

If a runner server is already running without the firewall, a warning is logged and the server is
left as it is. The firewall takes effect with the next server. To protect the running server right
away, apply the firewall yourself:

```bash
hcloud firewall apply-to-resource gitlab-runner --type server --server flexi-runner
```

### Notes

- **Don't add outbound rules unless you need them.** As soon as there is one, all other outbound
  traffic is blocked, including what the runner needs to install Docker and reach GitLab.
- If the firewall can't be applied, server creation fails and is retried on the next poll. The
  orchestrator never creates a server without the configured firewall.
- The firewall covers public IPv4 and IPv6, but not traffic in private Hetzner Networks.
- **It doesn't restrict CI jobs.** They connect from the runner's IP address, so any job can reach
  whatever trusts that address. Limit who can run jobs on the runner, e.g. with protected branches.

## Debug vs Release

| Feature          | Debug     | Release                              |
| ---------------- | --------- | ------------------------------------ |
| Polling interval | 15s       | 30s (from config)                    |
| Server deletion  | Immediate | After min. 20min + billing-optimized |

## GitLab API Usage / Rate Limits

GitLab.com enforces API rate limits (stricter on the Free tier). To stay within them:

- The project list (non-archived projects only) is cached and refreshed every `project_refresh_minutes`
- Each poll makes **one** jobs request per project (pending + running combined; more only if a project has 100+ active jobs) and stops at the first matching job
- While a server is running, GitLab is only polled when the server could actually be deleted (deletion window)
- On HTTP 429 the scan is aborted and polling pauses for the `Retry-After` duration

Rough worst case while idle: `3600 / poll_interval_seconds × number_of_projects` requests per hour.
With many projects, increase `poll_interval_seconds` accordingly (up to 300s; idle servers are
only deleted within a ~10-minute window per billing hour, so longer intervals could miss it).

## Billing Optimization

Hetzner charges per **started hour from server creation**.

Example:

- Server created at 14:47
- Pipeline finished at 15:10 (server ran 23min)
- Next billing cycle: 15:47
- Server is deleted at 15:42 (5min buffer)
  This ensures that if the server is needed again, the runner doesn't have to be set up again. Hetzner charges per started hour, meaning 5x10min = 5x60min billed.

## Logs

- `logs/orchestrator.log` - Detailed logs (daily rotation)
- `logs/runner_usage.csv` - Server usage documentation

### CSV Format

```csv
timestamp,event,server_id,project,pipeline_id,reason,duration_minutes
2026-01-14T10:30:00Z,START,12345678,mygroup/myproject,9876,pipeline_pending,
2026-01-14T11:15:00Z,STOP,12345678,,,all_pipelines_done,45
```
