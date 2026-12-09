//! `meridian logs <component> [--since <duration>] [--previous]`: what a
//! component's pods printed (the module above says the command in full).

use super::{component_of, json, selector, Asked, Cluster, SIDECAR};

/// `10m`, `1h`, `30s`, `2d`: a span kubectl's `--since` takes.
pub fn is_since(given: &str) -> bool {
    let digits = given.trim_end_matches(['s', 'm', 'h', 'd']);
    given.len() > digits.len()
        && given.len() == digits.len() + 1
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
}

/// A span as kubectl's `--since` takes it: Go's durations, which stop at
/// hours, so days (`1d`, which the help offers) are said in hours (`24h`).
/// Asked only of a span `is_since` passed.
pub fn kubectl_since(given: &str) -> String {
    match given.strip_suffix('d').map(str::parse::<u64>) {
        Some(Ok(days)) => format!("{}h", days.saturating_mul(24)),
        _ => given.to_string(),
    }
}

/// What `meridian logs` was asked beside the component.
#[derive(Debug, Clone, Default)]
pub struct Read {
    pub since: Option<String>,
    pub previous: bool,
}

/// A Job's component: its label where it has one, else its name past the
/// release's own prefix, a revision's number dropped (`<prefix>-migrate-12`
/// is `migrate`).
fn job_component(job: &serde_json::Value, prefix: Option<&str>) -> Option<String> {
    if let Some(labelled) = job["metadata"]["labels"]["meridian.dev/component"].as_str() {
        return Some(labelled.to_string());
    }
    let name = job["metadata"]["name"].as_str()?;
    let past = name.strip_prefix(&format!("{}-", prefix?))?;
    let named = match past.rsplit_once('-') {
        Some((head, revision)) if revision.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => past,
    };
    (!named.is_empty()).then(|| named.to_string())
}

/// `meridian logs <component>`: what the component's pods printed, each line
/// under its pod's name; a plugin's, by its instance; a Job's, its newest
/// run's. Anything else is refused, naming what is the deployment's.
pub async fn logs(
    cluster: &dyn Cluster,
    asked: &Asked,
    component: &str,
    read: &Read,
) -> Result<String, String> {
    let ns = asked.namespace.as_str();
    if let Some(since) = &read.since {
        if !is_since(since) {
            return Err(format!(
                "--since takes a span, as 30s, 10m, 2h or 1d, not `{since}`"
            ));
        }
    }
    let workloads = json(
        cluster, // S9: kubectl get deployments; kubectl get statefulsets
        &[
            "get",
            "deployments,statefulsets",
            "-n",
            ns,
            "-l",
            &selector(&asked.release),
            "-o",
            "json",
        ],
    )
    .await?;
    let items: Vec<&serde_json::Value> = workloads["items"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let label =
        |w: &serde_json::Value, key: &str| w["metadata"]["labels"][key].as_str().map(String::from);
    let mut known: Vec<String> = items
        .iter()
        .filter_map(|w| component_of(w).map(String::from))
        .filter(|name| name != SIDECAR)
        .collect();
    let instances: Vec<String> = items
        .iter()
        .filter(|w| component_of(w) == Some(SIDECAR))
        .filter_map(|w| label(w, "meridian.dev/instance"))
        .collect();
    // The release's own prefix, from a component's workload name.
    let prefix = items.iter().find_map(|w| {
        let name = w["metadata"]["name"].as_str()?;
        let component = component_of(w)?;
        name.strip_suffix(&format!("-{component}"))
            .map(String::from)
    });
    let chosen = if known.iter().any(|name| name == component) {
        format!(
            "app.kubernetes.io/instance={},meridian.dev/component={component}",
            asked.release
        )
    } else if instances.iter().any(|name| name == component) {
        format!(
            "app.kubernetes.io/instance={},meridian.dev/instance={component}",
            asked.release
        )
    } else {
        // The release's Jobs, by component, the newest run of each.
        let jobs = json(
            cluster, // S9: kubectl get jobs
            &[
                "get",
                "jobs",
                "-n",
                ns,
                "-l",
                &format!("app.kubernetes.io/instance={}", asked.release),
                "-o",
                "json",
            ],
        )
        .await
        .unwrap_or_default();
        let mut runs: Vec<(String, String, String)> = jobs["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|job| {
                Some((
                    job_component(job, prefix.as_deref())?,
                    job["metadata"]["creationTimestamp"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    job["metadata"]["name"].as_str()?.to_string(),
                ))
            })
            .collect();
        runs.sort();
        known.extend(runs.iter().map(|(name, _, _)| name.clone()));
        match runs.iter().rev().find(|(name, _, _)| name == component) {
            Some((_, _, job)) => format!("job-name={job}"),
            None => {
                known.sort();
                known.dedup();
                let mut said = format!(
                    "`{component}` is not a component of {} in {ns}: {}",
                    asked.release,
                    known.join(", ")
                );
                if !instances.is_empty() {
                    let mut instances = instances;
                    instances.sort();
                    said.push_str(&format!("; its plugins: {}", instances.join(", ")));
                }
                return Err(said);
            }
        }
    };
    let since_flag = read
        .since
        .as_ref()
        .map(|s| format!("--since={}", kubectl_since(s)));
    let mut arguments = vec![
        "logs",
        "-n",
        ns,
        "-l",
        chosen.as_str(),
        "--all-containers",
        "--prefix",
        "--tail=-1",
        "--max-log-requests=20",
    ];
    if read.previous {
        arguments.push("--previous");
    }
    if let Some(flag) = &since_flag {
        arguments.push(flag);
    }
    // S9: kubectl logs
    cluster.kubectl(&arguments).await.map_err(|failed| {
        if read.previous && failed.contains("not found") {
            format!(
                "no container of {component} has restarted, so there is nothing from before a \
                 restart to print: `meridian logs {component}` prints what it says now"
            )
        } else {
            failed
        }
    })
}
