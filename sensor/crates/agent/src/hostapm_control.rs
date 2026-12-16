//! APM on a host from Artemis Insight (agent 0.19.11), as the cluster
//! controller does for workloads: each request reports what this host could
//! trace (IIS application pools on Windows Server, systemd services and
//! Docker containers with a known runtime on a Linux VM) and what is on; the answer names the group's
//! choice per application, and the host turns each one it has on or off.
//! Only the application that changes is recycled or restarted. A failure is
//! reported on the application and tried again after ten minutes.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const RETRY: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Target {
    /// "pool" (IIS), "unit" (systemd) or "container" (Docker).
    pub kind: &'static str,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lang: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub service: String,
    pub on: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// A container's choice as this host keeps it: it applies when Docker
    /// next creates the container, so `on` (what runs) may lag behind it.
    #[serde(skip)]
    pub chosen: Option<bool>,
}

/// One application the group wants on or off.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Order {
    pub name: String,
    pub on: bool,
    #[serde(default)]
    pub lang: String,
}

static FAILED: Mutex<BTreeMap<String, (String, Instant)>> = Mutex::new(BTreeMap::new());

/// What this host could trace, with the last failure on each.
pub fn targets() -> Vec<Target> {
    let failed = FAILED.lock().map(|f| f.clone()).unwrap_or_default();
    let error = |name: &str| failed.get(name).map(|(e, _)| e.clone()).unwrap_or_default();
    if cfg!(windows) {
        crate::hostapm_iis::targets()
            .into_iter()
            .map(|(pool, service, on)| Target {
                kind: "pool",
                error: error(&pool),
                name: pool,
                lang: "dotnet".into(),
                service,
                on,
                chosen: None,
            })
            .collect()
    } else {
        #[cfg_attr(windows, allow(unused_mut))]
        let mut out: Vec<Target> = crate::hostapm::targets()
            .into_iter()
            .map(|(unit, lang, on)| Target {
                kind: "unit",
                error: error(&unit),
                service: unit.trim_end_matches(".service").to_string(),
                name: unit,
                lang,
                on,
                chosen: None,
            })
            .collect();
        #[cfg(unix)]
        out.extend(crate::docker_apm::targets().into_iter().map(|f| {
            let failed = error(&f.name);
            Target {
                kind: "container",
                error: if failed.is_empty() { f.note } else { failed },
                name: f.name,
                lang: f.lang,
                service: f.service,
                on: f.on,
                chosen: Some(f.chosen),
            }
        }));
        out
    }
}

/// Turns on or off each application the orders name that this host has and
/// that is not as ordered. Applications the orders leave out stay as they are.
pub fn follow(orders: &[Order]) {
    let current = targets();
    for (target, order) in plan(&current, orders) {
        let due = FAILED
            .lock()
            .map(|f| {
                f.get(&target.name)
                    .is_none_or(|(_, at)| at.elapsed() > RETRY)
            })
            .unwrap_or(true);
        if !due {
            continue;
        }
        let result = apply(&target, &order);
        if let Ok(mut f) = FAILED.lock() {
            match &result {
                Ok(()) => {
                    f.remove(&target.name);
                }
                Err(e) => {
                    f.insert(target.name.clone(), (e.clone(), Instant::now()));
                }
            }
        }
        let verb = if order.on { "APM on" } else { "APM off" };
        match result {
            Ok(()) => crate::log::info(verb, &[("application", &target.name)]),
            Err(e) => crate::log::warn(
                &format!("{verb} failed"),
                &[("application", &target.name), ("err", &e)],
            ),
        }
    }
    // A choice already met clears its old failure.
    if let Ok(mut f) = FAILED.lock() {
        f.retain(|name, _| {
            !orders.iter().any(|o| {
                o.name == *name
                    && current
                        .iter()
                        .any(|t| t.name == *name && t.chosen.unwrap_or(t.on) == o.on)
            })
        });
    }
}

/// The applications to change: present on this host and not as ordered.
fn plan(current: &[Target], orders: &[Order]) -> Vec<(Target, Order)> {
    orders
        .iter()
        .filter_map(|o| {
            current
                .iter()
                .find(|t| t.name == o.name && t.chosen.unwrap_or(t.on) != o.on)
                .map(|t| (t.clone(), o.clone()))
        })
        .collect()
}

fn apply(target: &Target, order: &Order) -> Result<(), String> {
    if cfg!(windows) {
        let pool = crate::hostapm_iis::pool_name(&target.name)?;
        if order.on {
            crate::hostapm_iis::enable(&pool, &crate::hostapm_iis::default_service(&pool), true)
        } else {
            crate::hostapm_iis::disable(&pool, true)
        }
    } else {
        #[cfg(unix)]
        if target.kind == "container" {
            let lang = if order.lang.is_empty() {
                &target.lang
            } else {
                &order.lang
            };
            return crate::docker_apm::set(&target.name, order.on, lang, &target.service, true);
        }
        let unit = crate::hostapm::unit_name(&target.name)?;
        if order.on {
            let lang = if order.lang.is_empty() {
                &target.lang
            } else {
                &order.lang
            };
            if lang.is_empty() {
                return Err("its runtime is not known: choose the language".into());
            }
            crate::hostapm::enable(&unit, lang, unit.trim_end_matches(".service"), true)
        } else {
            crate::hostapm::disable(&unit, true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(name: &str, on: bool) -> Target {
        Target {
            kind: "pool",
            name: name.into(),
            lang: String::new(),
            service: String::new(),
            on,
            error: String::new(),
            chosen: None,
        }
    }

    #[test]
    fn plans_only_what_differs_and_exists() {
        let current = vec![t("A", false), t("B", true), t("C", true)];
        let orders = vec![
            Order {
                name: "A".into(),
                on: true,
                lang: String::new(),
            },
            Order {
                name: "B".into(),
                on: true,
                lang: String::new(),
            },
            Order {
                name: "C".into(),
                on: false,
                lang: String::new(),
            },
            Order {
                name: "Z".into(),
                on: true,
                lang: String::new(),
            },
        ];
        let names: Vec<_> = plan(&current, &orders)
            .into_iter()
            .map(|(t, o)| (t.name, o.on))
            .collect();
        assert_eq!(
            names,
            vec![("A".to_string(), true), ("C".to_string(), false)]
        );
    }

    #[test]
    fn a_container_follows_its_kept_choice_not_what_runs() {
        let waiting = Target {
            kind: "container",
            chosen: Some(true),
            ..t("docker:utt:app", false)
        };
        let on = Order {
            name: "docker:utt:app".into(),
            on: true,
            lang: String::new(),
        };
        assert!(plan(&[waiting.clone()], &[on.clone()]).is_empty());
        let off = Order { on: false, ..on };
        assert_eq!(plan(&[waiting], &[off]).len(), 1);
    }

    #[test]
    fn orders_read_from_the_answer() {
        let o: Vec<Order> = serde_json::from_str(r#"[{"name":"TelephonyApi","on":true},{"name":"orders.service","on":false,"lang":"java"}]"#).unwrap();
        assert_eq!(o[1].lang, "java");
        assert!(o[0].on);
    }
}
