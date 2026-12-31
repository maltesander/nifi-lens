# Integration test fixture

Two NiFi versions in Docker with a sample flow: running pipelines, a queue under back pressure,
bulletins, versioned process groups, parameter contexts and access policies.

| Service | Port |
|---|---|
| NiFi 2.6.0, standalone | 8443 |
| NiFi 2.13.0, two nodes with ZooKeeper | 8444, 8445 |
| NiFi Registry 2.6.0 | 18080 |

## Run the tests

```bash
./integration-tests/run.sh
```

This starts the containers, adds the sample flow, runs the tests marked `#[ignore]`, and stops the
containers.

## Keep it running

```bash
./integration-tests/scripts/generate-certs.sh   # once
./integration-tests/scripts/download-nars.sh    # once, adds the Parquet writer
docker compose -f integration-tests/docker-compose.yml up -d --wait

chmod 0600 integration-tests/nifilens-config.toml
export NIFILENS_IT_PASSWORD=adminpassword123
for context in dev-nifi-2-6-0 dev-nifi-2-13-0; do
    cargo run -p nifilens-fixture-seeder -- \
        --config integration-tests/nifilens-config.toml --context "$context"
done

cargo run -- --config integration-tests/nifilens-config.toml --context dev-nifi-2-13-0
```

Add the sample flow to 2.6.0 first. The flow in 2.13.0 sends data to it, and the seeder waits for its
input ports.

The TLS certificate check needs the names of the nodes in `/etc/hosts`:

```text
127.0.0.1 nifi-2-6-0 nifi-2-13-0-node1 nifi-2-13-0-node2
```

## Seeder options

- `--skip-if-seeded`: do nothing if the sample flow exists.
- `--break-after <duration>` (default `0s`): wait before breaking the flow. The seeder sets the
  parameter `usd_rate` of `fixture-pc-orders` to `oops`. From then on `orders-pipeline/transform`
  sends every flowfile to `deadletter`. This leaves bulletins, a queue, and an action history to
  investigate.

## Users

Only `admin` can log in, with the password `adminpassword123`. `alice`, `bob`, `carol` and the group
`ops-team` exist to give the Access view something to show. Do not use these credentials or
certificates anywhere else.
