//! Range checks for the `[polling.cluster]` cadences in `config.toml`.

use std::time::Duration;

use super::PollingConfig;

/// No cadence may be faster than this, or the fetcher would poll in a loop.
const FLOOR: Duration = Duration::from_millis(500);

const SECOND: u64 = 1;
const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

/// Name, value, and the recommended range in seconds.
type Knob<'a> = (&'static str, &'a mut Duration, u64, u64);

fn knobs(cfg: &mut PollingConfig) -> [Knob<'_>; 13] {
    let c = &mut cfg.cluster;
    [
        (
            "root_pg_status",
            &mut c.root_pg_status,
            5 * SECOND,
            5 * MINUTE,
        ),
        (
            "controller_services",
            &mut c.controller_services,
            5 * SECOND,
            5 * MINUTE,
        ),
        (
            "controller_status",
            &mut c.controller_status,
            5 * SECOND,
            5 * MINUTE,
        ),
        (
            "system_diagnostics",
            &mut c.system_diagnostics,
            10 * SECOND,
            10 * MINUTE,
        ),
        ("bulletins", &mut c.bulletins, SECOND, 5 * MINUTE),
        ("cluster_nodes", &mut c.cluster_nodes, SECOND, 5 * MINUTE),
        (
            "connections_by_pg",
            &mut c.connections_by_pg,
            5 * SECOND,
            5 * MINUTE,
        ),
        (
            "version_control",
            &mut c.version_control,
            5 * SECOND,
            10 * MINUTE,
        ),
        (
            "parameter_context_bindings",
            &mut c.parameter_context_bindings,
            5 * SECOND,
            10 * MINUTE,
        ),
        (
            "reporting_tasks",
            &mut c.reporting_tasks,
            5 * SECOND,
            10 * MINUTE,
        ),
        (
            "status_history",
            &mut c.status_history,
            5 * SECOND,
            10 * MINUTE,
        ),
        ("about", &mut c.about, MINUTE, HOUR),
        ("tls_certs", &mut c.tls_certs, MINUTE, 24 * HOUR),
    ]
}

/// Raise every cadence to at least `FLOOR` and describe the values outside the
/// recommended range.
pub(crate) fn check_cadences(cfg: &mut PollingConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    for (name, value, min, max) in knobs(cfg) {
        let (min, max) = (Duration::from_secs(min), Duration::from_secs(max));
        if *value < FLOOR {
            warnings.push(format!(
                "polling.cluster.{name} = {value:?} is too fast; using {FLOOR:?}"
            ));
            *value = FLOOR;
        } else if *value < min {
            warnings.push(format!(
                "polling.cluster.{name} = {value:?} is below the recommended minimum {min:?}; \
                 the cluster may be hammered"
            ));
        } else if *value > max {
            warnings.push(format!(
                "polling.cluster.{name} = {value:?} is above the recommended maximum {max:?}; \
                 the UI may feel stale"
            ));
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_in_range() {
        assert_eq!(
            check_cadences(&mut PollingConfig::default()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn values_outside_the_range_warn_and_stay() {
        let mut cfg = PollingConfig::default();
        cfg.cluster.root_pg_status = Duration::from_secs(1);
        cfg.cluster.about = Duration::from_secs(2 * HOUR);
        let warnings = check_cadences(&mut cfg);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("root_pg_status = 1s is below"));
        assert!(warnings[1].contains("about = 7200s is above"));
        assert_eq!(cfg.cluster.root_pg_status, Duration::from_secs(1));
    }

    #[test]
    fn zero_is_raised_to_the_floor() {
        let mut cfg = PollingConfig::default();
        cfg.cluster.cluster_nodes = Duration::ZERO;
        assert_eq!(check_cadences(&mut cfg).len(), 1);
        assert_eq!(cfg.cluster.cluster_nodes, FLOOR);
    }
}
