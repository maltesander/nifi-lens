# nifi-lens

A keyboard-driven terminal UI to observe and debug Apache NiFi 2.x: browse flows, follow
bulletins, search provenance, and trace flowfiles. It never changes your flows.

[![CI](https://github.com/maltesander/nifi-lens/actions/workflows/ci.yml/badge.svg)](https://github.com/maltesander/nifi-lens/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/nifi-lens.svg)](https://crates.io/crates/nifi-lens)
[![Docs.rs](https://docs.rs/nifi-lens/badge.svg)](https://docs.rs/nifi-lens)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
![MSRV: 1.89](https://img.shields.io/badge/MSRV-1.89-blue.svg)

![Overview tab](assets/screenshots/overview.png)

[Tabs](#tabs) | [Install](#install) | [Quick start](#quick-start) |
[Keybindings](KEYBINDINGS.md) | [Configuration](#configuration) |
[Permissions](#nifi-permissions) | [Troubleshooting](#troubleshooting)

## Tabs

| Tab | Question | What you get |
|---|---|---|
| **Overview** | Is the cluster OK? | Component states, bulletin rate, queues close to back pressure, disk, heap, GC and TLS certificate expiry per node, reporting tasks |
| **Bulletins** | What is it complaining about? | Live list with filters and search. Repeated errors become one row with a count |
| **Browser** | Where is X, and what is it doing? | Flow tree with details, properties, queue contents, parameter contexts, drift from the registry, action history, and access policies |
| **Events** | What just happened? | Provenance search over all nodes, and a watch mode that follows new events |
| **Tracer** | Why did this flowfile fail? | Lineage by flowfile UUID, attribute changes, and content with a diff (text, JSON, CSV, Avro, Parquet) |

The tabs are linked. For example, jump from a bulletin to its processor, from there to its events,
and from an event to the trace of the flowfile. `Shift+F` finds any component by name.

<details>
<summary>More screenshots</summary>

| | |
|---|---|
| Node details | ![Node details](assets/screenshots/overview_node.png) |
| Bulletins | ![Bulletins tab](assets/screenshots/bulletins.png) |
| Browser | ![Browser tab](assets/screenshots/browser.png) |
| Changes since the last commit to the registry | ![Version control modal](assets/screenshots/browser_version.png) |
| Parameter contexts | ![Parameter context modal](assets/screenshots/browser_parameter.png) |
| Action history | ![Action history modal](assets/screenshots/browser_actions.png) |
| Events | ![Events tab](assets/screenshots/events.png) |
| Tracer, attribute changes | ![Tracer attributes](assets/screenshots/tracer_attributes.png) |
| Tracer, content | ![Tracer content](assets/screenshots/tracer_content.png) |

</details>

## Install

```bash
# Homebrew (macOS, Linux)
brew install maltesander/tap/nifi-lens

# Installer script (macOS, Linux)
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/maltesander/nifi-lens/releases/latest/download/nifi-lens-installer.sh | sh

# From source, needs Rust
cargo install nifi-lens --locked
```

```powershell
# Windows
powershell -c "irm https://github.com/maltesander/nifi-lens/releases/latest/download/nifi-lens-installer.ps1 | iex"
```

Binaries are also attached to each
[release](https://github.com/maltesander/nifi-lens/releases/latest). The program is called
`nifilens`.

## Quick start

1. Run `nifilens config init`. It writes a commented config file and prints its path.
2. Set the URL and the user in that file:

   ```toml
   current_context = "dev"

   [[contexts]]
   name = "dev"
   url = "https://nifi-dev.internal:8443"

   [contexts.auth]
   type = "password"
   username = "admin"
   password_env = "NIFILENS_DEV_PASSWORD"
   ```

3. Start it:

   ```bash
   export NIFILENS_DEV_PASSWORD=...
   nifilens
   ```

Press `?` for the keys of the current view. All keys are listed in [KEYBINDINGS.md](KEYBINDINGS.md).

## Configuration

| Platform | Config file | Logs |
|---|---|---|
| Linux | `~/.config/nifilens/config.toml` | `~/.local/state/nifilens/` |
| macOS | `~/Library/Application Support/nifilens/config.toml` | `~/Library/Caches/nifilens/` |
| Windows | `%APPDATA%\nifilens\config\config.toml` | `%LOCALAPPDATA%\nifilens\cache\` |

On Linux and macOS the config file must be readable only by you (`chmod 0600`). `XDG_CONFIG_HOME`
and `XDG_STATE_HOME` are used when set.

### Contexts

A context is one cluster. Add a `[[contexts]]` block for each, and switch with `Shift+K` or
`--context`.

| Key | Meaning |
|---|---|
| `name`, `url` | Required |
| `ca_cert_path` | PEM file with an extra CA to trust |
| `insecure_tls` | `true` accepts any certificate. Only for local tests |
| `proxy_url`, `http_proxy_url`, `https_proxy_url` | Proxy for all, HTTP, or HTTPS traffic |
| `proxied_entities_chain` | For example `"<user1><user2>"`, when a proxy acts for users |

These keys go **above** `[contexts.auth]`, because TOML adds later keys to that table.

| `type` in `[contexts.auth]` | Keys |
|---|---|
| `password` | `username`, and `password_env` or `password` |
| `token` | `token_env` or `token` |
| `mtls` | `client_identity_path`: PEM file with the private key and the certificate chain |

The `_env` keys name an environment variable. They are better than a secret in the file.

### Options

All are optional. These are the defaults:

```toml
[ui]
timestamp_format = "short"      # short, iso or human
timestamp_tz     = "utc"        # utc or local

[bulletins]
ring_size = 5000                # bulletins kept, 100 to 100000

[events]
watch_buffer_size = 2000        # events kept in watch mode, 100 to 20000
watch_retry_max   = "60s"       # longest pause between retries

[tracer.ceiling]                # limits per side, "0" for no limit
text    = "4 MiB"               # text and hex content
tabular = "64 MiB"              # Avro and Parquet files
diff    = "16 MiB"              # content to compare

[polling.cluster]
root_pg_status             = "10s"
controller_services        = "10s"
controller_status          = "10s"
system_diagnostics         = "30s"
bulletins                  = "5s"
cluster_nodes              = "5s"
connections_by_pg          = "15s"
version_control            = "30s"
parameter_context_bindings = "30s"
reporting_tasks            = "30s"
status_history             = "30s"
events_tail                = "2s"   # watch mode
about                      = "5m"
tls_certs                  = "1h"
max_interval               = "60s"  # a slow cluster is polled less often, up to this
jitter_percent             = 20     # random variation of each interval
batch_concurrency          = 16     # parallel requests per process group fetch
```

Durations are written like `"750ms"`, `"10s"` or `"1h30m"`. Data that only some tabs need is
not polled while they are closed.

### Command line

| Flag | Meaning |
|---|---|
| `--config <PATH>` | Use another config file |
| `--context <NAME>` | Use another context than `current_context` |
| `--log-level <LEVEL>` | `off`, `error`, `warn`, `info` (default), `debug` or `trace` |
| `--debug` | Short for `--log-level debug` |
| `--no-color` | No colors. The `NO_COLOR` variable does the same |

`NIFILENS_LOG` or `RUST_LOG` set the log level too, or a full filter such as
`nifi_lens=debug,nifi_rust_client=info`.

## NiFi permissions

`nifi-lens` only reads. Its `POST` and `DELETE` requests create and remove its own provenance,
lineage, and queue listing queries. It needs these policies:

| Policy | Needed for |
|---|---|
| `view the UI` | Everything |
| `access the controller` | Component counts, cluster nodes, reporting tasks |
| `view system diagnostics` | Heap, GC and disk usage |
| `query provenance` | Events and Tracer |
| `view the component` on the root process group | Browser, bulletins, status |
| `view the data` on the root process group | Optional: queue contents, flowfile attributes and content |
| `access the policies`, `access users/user groups` | Optional: the Access view |

Without an optional policy, only that view shows an error. No `modify` policy is needed for flows.

## Compatibility

Every release is tested with NiFi **2.6.0** (standalone) and **2.13.0** (cluster). The client
library also knows the versions between them.

## Troubleshooting

- **The certificate check of a node fails:** `nifi-lens` connects to each node at the address that
  the cluster reports. That name must resolve on your machine.
- **`nifi-lens` cannot decode a Parquet file:** the format keeps its metadata at the end, so the
  whole file must fit into `tabular`. You can still save the content to a file.
- **The refresh time in the status bar is red:** no request succeeded for 5 minutes, so the data
  is old.
- **Anything else:** run with `--debug` and look at the newest log file. The last 14 days are kept.
  `F12` writes the active keys and polling state to the log.

## Development

[AGENTS.md](AGENTS.md) describes the architecture, build, tests and releases.
[integration-tests/README.md](integration-tests/README.md) shows how to run `nifi-lens` against
local NiFi containers with sample flows.

## License

[Apache-2.0](LICENSE)
