//! Upgrading: the checks, Helm, the wait, the cleanup.
//!
//! Everything here touches the world, through a `Machine` a test can be.
//! What can be decided without touching it is in the parent module.

use std::collections::BTreeSet;
use std::time::Duration;

use tokio::time::Instant;

use super::certificate_host;
use super::watch::{Step, Watch};
use super::{
    archive_in, chart_of, database_set, direction, image_in, installed, jobs, left_by_a_restart,
    leftovers, merged, migration, patroni_move, plugin_floors, pods, progress, reached_in,
    release_finding, restarted, restarts, running_images, set_values, skip_policy, target_image,
    to_relaunch, values_files, workloads, Asked, CertificateStep, Chart, Direction, Installed,
    JobState, Plan, Report, HELM_MINIMUM,
};
use crate::doctor::{checks, Failure, Finding, Machine};

/// What the checks found.
pub enum Checked {
    /// Every check passed: this is what would be done.
    Upgrade(Box<Plan>),
    /// Already at the target version: nothing to do, which is success.
    Current(String),
    /// A check stopped it, and nothing was changed.
    Refused,
}

async fn helm(machine: &dyn Machine) -> (Finding, Option<(u32, u32)>) {
    // S9: helm version
    let said = match machine.run("helm", &["version", "--short"]).await {
        Ok(said) => said,
        Err(failed) => {
            let stops = Finding::Stops {
                what: match &failed {
                    Failure::Missing(_) => "helm is not installed here".to_string(),
                    Failure::Said(said) => format!("helm does not run here: {said}"),
                },
                fix: "Install Helm 3.14 or newer. This drives your own helm.".into(),
            };
            return (stops, None);
        }
    };
    let version = checks::version(&said);
    let finding = match version {
        Some(found) if found >= HELM_MINIMUM => Finding::Fine(format!(
            "helm {}.{} upgrades with --reset-then-reuse-values",
            found.0, found.1
        )),
        Some((major, minor)) => Finding::Stops {
            what: format!("helm is {major}.{minor}"),
            fix: format!(
                "Install {}.{} or newer: an upgrade needs --reset-then-reuse-values, which \
                 applies the new chart's defaults under the deployment's own values. \
                 --reuse-values would keep the old chart's image.",
                HELM_MINIMUM.0, HELM_MINIMUM.1
            ),
        },
        None => Finding::Unknown {
            what: "helm's version could not be read".into(),
            why: format!("`helm version --short` said {said:?}"),
        },
    };
    (finding, version)
}

async fn cluster(machine: &dyn Machine, namespace: &str) -> Vec<Finding> {
    // S9: kubectl cluster-info
    match machine.run("kubectl", &["cluster-info"]).await {
        Ok(_) => {}
        Err(Failure::Missing(program)) => {
            return vec![Finding::Stops {
                what: format!("{program} is not installed here"),
                fix: "Install kubectl. This drives your own, so what it is pointed at is what \
                      gets upgraded."
                    .into(),
            }]
        }
        Err(Failure::Said(failed)) => {
            return vec![Finding::Stops {
                what: format!("no cluster is reachable: {failed}"),
                fix: "Point KUBECONFIG at the cluster this deployment runs in.".into(),
            }]
        }
    }
    let mut findings = vec![Finding::Fine("the cluster is reachable".into())];
    // Asked of the cluster, before anything is changed: an upgrade that can
    // replace the Deployments and then not run the migration is half done.
    for (verb, resource) in [
        ("patch", "deployments"),
        ("create", "jobs"),
        ("delete", "jobs"),
    ] {
        let allowed = machine // S9: kubectl auth can-i
            .run(
                "kubectl",
                &["auth", "can-i", verb, resource, "-n", namespace],
            )
            .await;
        findings.push(match allowed {
            Ok(said) if said.trim() == "yes" => {
                Finding::Fine(format!("this account may {verb} {resource} in {namespace}"))
            }
            // kubectl says "no" and exits 1, so a refusal arrives as either.
            Ok(said) | Err(Failure::Said(said)) if said.trim().starts_with("no") => {
                Finding::Stops {
                    what: format!("this account may not {verb} {resource} in {namespace}"),
                    fix: format!(
                        "An upgrade is made with your own cluster rights. Ask for the right to \
                         {verb} {resource} in {namespace}."
                    ),
                }
            }
            other => Finding::Unknown {
                what: format!("whether this account may {verb} {resource} is unknown"),
                why: match other {
                    Ok(said) => said,
                    Err(failed) => failed.to_string(),
                },
            },
        });
    }
    findings
}

/// The nodes' disk, as `doctor` reads it, with what an upgrade adds to it:
/// every new image is pulled onto a node, so a node already short of disk is
/// made shorter, and the new pods are scheduled nowhere.
async fn disk(machine: &dyn Machine) -> Vec<Finding> {
    const PULLS: &str = "An upgrade pulls the new version's images onto the node, which takes \
                         more of the disk it is short of.";
    checks::disk(machine)
        .await
        .into_iter()
        .map(|finding| match finding {
            Finding::Stops { what, fix } => Finding::Stops {
                what,
                fix: format!("{PULLS} {fix}"),
            },
            Finding::Worth { what, why } => Finding::Worth {
                what,
                why: format!("{PULLS} {why}"),
            },
            other => other,
        })
        .collect()
}

pub(crate) async fn release(
    machine: &dyn Machine,
    asked: &Asked,
) -> Result<Option<Installed>, String> {
    let filter = format!("^{}$", asked.release);
    // Every status an upgrade must refuse as well as the one it proceeds
    // from. Named, because Helm 3 lists only deployed and failed unless told
    // and Helm 4 has no --all.
    let listed = machine // S9: helm list
        .run(
            "helm",
            &[
                "list",
                "--namespace",
                &asked.namespace,
                "--filter",
                &filter,
                "--deployed",
                "--failed",
                "--pending",
                "--uninstalling",
                "-o",
                "json",
            ],
        )
        .await
        .map_err(|failed| failed.to_string())?;
    installed(&listed, &asked.release)
}

/// Whether Helm applied the release's newest revision on the server. Asked
/// of Helm 4, which records it.
async fn applied_on_server(machine: &dyn Machine, asked: &Asked) -> Result<bool, Failure> {
    // Why helm: only Helm's own record of a revision says how it was
    // applied, which is how Helm 4 applies the next one.
    let metadata = machine // S9: helm get metadata
        .run(
            "helm",
            &[
                "get",
                "metadata",
                &asked.release,
                "--namespace",
                &asked.namespace,
                "-o",
                "json",
            ],
        )
        .await?;
    super::applied_on_server(&metadata).map_err(Failure::Said)
}

/// Each Secret's name and managed fields, one line each: what a Secret
/// holds is never asked for.
const LAUNCHED_SECRET_MANAGERS: &str =
    r#"jsonpath={range .items[*]}{.metadata.name}{"\t"}{.metadata.managedFields}{"\n"}{end}"#;

/// Whether Helm ever applied on the server the Secret that keeps the
/// launched plugins' credentials. Why it could not be read otherwise, with
/// nothing of what the release's Secrets hold.
async fn launched_secret_applied_on_server(
    machine: &dyn Machine,
    asked: &Asked,
) -> Result<bool, String> {
    // Why kubectl: Helm keeps how it applied only the revisions it still
    // has, and Helm 3 keeps none of it. The Secret's managed fields, which
    // only the cluster holds, say whether a server-side apply of Helm's
    // still owns it.
    let listed = machine // S9: kubectl get secrets
        .run(
            "kubectl",
            &[
                "get",
                "secrets",
                "-n",
                &asked.namespace,
                "-l",
                &asked.selector(),
                "-o",
                LAUNCHED_SECRET_MANAGERS,
                "--show-managed-fields",
            ],
        )
        .await
        .map_err(|failed| failed.to_string())?;
    super::launched_secret_applied_on_server(&listed)
}

async fn target(machine: &dyn Machine, asked: &Asked) -> Result<Chart, Finding> {
    let mut arguments = vec!["show", "chart", asked.chart.as_str()];
    if let Some(version) = &asked.chart_version {
        arguments.extend(["--version", version.as_str()]);
    }
    let fix = "The chart's registry could not answer for that version: check --chart-version \
               against the versions published, or leave it out for the latest; --chart names \
               the chart it was installed from.";
    let shown = machine // S9: helm show chart
        .run("helm", &arguments)
        .await
        .map_err(|failed| Finding::Stops {
            what: match &asked.chart_version {
                Some(version) => format!("{} {version} could not be found: {failed}", asked.chart),
                None => format!("{} could not be read: {failed}", asked.chart),
            },
            fix: fix.into(),
        })?;
    chart_of(&shown).ok_or_else(|| Finding::Stops {
        what: format!("{} states no name and version", asked.chart),
        fix: fix.into(),
    })
}

/// Every check, said in the order made, and what would be done if they all
/// pass. Nothing here changes anything.
/// Whether Helm applies this upgrade on the server, or what stops it. Made
/// among the checks, and again just before the upgrade.
///
/// Helm 4 applies a release as it last applied it (its
/// `--server-side=auto`), so that is asked of Helm unless it is known to be
/// Helm 3, which only ever merges on the client; a version that could not
/// be read is asked too. Not read, or not read as what Helm says, it stops
/// the upgrade rather than be guessed.
///
/// A merge on the client over a launched plugins' Secret that Helm once
/// applied on the server, while launched plugins hold a credential
/// (`workloads`, as listed), stops it too, naming them. The Secret is
/// asked, not Helm's history: a revision Helm no longer keeps, or a
/// rollback to one Helm 3 made, hides it there.
async fn applies_on_server(
    machine: &dyn Machine,
    asked: &Asked,
    helm_version: Option<(u32, u32)>,
    workloads: &str,
) -> Result<bool, Finding> {
    let helm_3 = helm_version.is_some_and(|(major, _)| major < 4);
    if !helm_3 {
        let applied = applied_on_server(machine, asked)
            .await
            .map_err(|failed| Finding::Stops {
                what: format!(
                    "how Helm last applied {} could not be read: {failed}",
                    asked.release
                ),
                fix: "The upgrade forces the chart's counts only where Helm applies on the \
                      server, and would fail part-way on a wrong guess. `helm get metadata` \
                      must answer for the release."
                    .into(),
            })?;
        if applied {
            return Ok(true);
        }
    }
    let launched = serde_json::from_str::<serde_json::Value>(workloads)
        .ok()
        .and_then(|listed| super::launched_instances(&listed));
    if launched.as_ref().is_some_and(Vec::is_empty) {
        return Ok(false);
    }
    match launched_secret_applied_on_server(machine, asked).await {
        Ok(false) => Ok(false),
        Ok(true) => Err(super::client_side_after_server_side(
            &asked.release,
            launched.as_deref(),
        )),
        Err(unread) => Err(Finding::Stops {
            what: format!(
                "whether the Secret that keeps {}'s launched plugins' credentials was ever \
                 applied on the server could not be read: {unread}",
                asked.release
            ),
            fix: "Helm would merge this upgrade on the client, which is refused over a Secret \
                  once applied on the server while plugins are launched. `kubectl get secrets` \
                  must answer for the release's namespace."
                .into(),
        }),
    }
}

pub async fn check(machine: &dyn Machine, asked: &Asked, watch: &mut dyn Watch) -> Checked {
    watch.begin(Step::Checks);
    let checked = checks_made(machine, asked, watch).await;
    watch.end(Step::Checks, !matches!(checked, Checked::Refused));
    checked
}

async fn checks_made(machine: &dyn Machine, asked: &Asked, say: &mut dyn Watch) -> Checked {
    let (helm_found, helm_version) = helm(machine).await;
    let mut findings = vec![helm_found];
    findings.extend(cluster(machine, &asked.namespace).await);
    let stopped = |findings: &[Finding]| findings.iter().any(Finding::stops);
    let refuse = |findings: &[Finding], say: &mut dyn Watch| {
        for finding in findings {
            say.say(&format!("{finding}"));
        }
        say.say("\nNothing was changed. Each check that stopped it says what to do above.");
        Checked::Refused
    };
    if stopped(&findings) {
        return refuse(&findings, say);
    }
    findings.extend(disk(machine).await);
    if stopped(&findings) {
        return refuse(&findings, say);
    }

    let from = match release(machine, asked).await {
        Ok(from) => from,
        Err(failed) => {
            findings.push(Finding::Stops {
                what: format!("the release could not be read: {failed}"),
                fix: format!(
                    "`meridian status {}` says whether the release is there.",
                    crate::status::scope(&asked.release, &asked.namespace)
                ),
            });
            return refuse(&findings, say);
        }
    };
    findings.push(release_finding(asked, from.as_ref()));
    let Some(from) = from.filter(|_| !stopped(&findings)) else {
        return refuse(&findings, say);
    };

    let to = match target(machine, asked).await {
        Ok(to) => to,
        Err(stops) => {
            findings.push(stops);
            return refuse(&findings, say);
        }
    };
    if to.name != from.chart {
        findings.push(Finding::Stops {
            what: format!(
                "{} runs the chart {}, and {} is {}",
                asked.release, from.chart, asked.chart, to.name
            ),
            fix: "An upgrade moves a release to a newer version of its own chart. --chart names \
                  the one it was installed from."
                .into(),
        });
        return refuse(&findings, say);
    }
    findings.push(Finding::Fine(format!(
        "{} {} is published ({})",
        to.name, to.version, to.app_version
    )));

    // The deployment's own values, of which only `image`, where it is
    // reached and where its archive is are read; the rest of them, its enrolment code among them, is
    // never kept or printed.
    let own_read = machine // S9: helm get values
        .run(
            "helm",
            &[
                "get",
                "values",
                &asked.release,
                "--namespace",
                &asked.namespace,
                "-o",
                "json",
            ],
        )
        .await;

    // The person's -f files and --sets, read before anything is changed, and
    // what they change in the deployment's own values: paths only, never
    // values.
    let mut changes = Vec::new();
    let mut given: Vec<serde_json::Value> = Vec::new();
    let own: Option<serde_json::Value> = own_read
        .as_ref()
        .ok()
        .and_then(|said| serde_json::from_str(said.trim()).ok())
        .map(|own: serde_json::Value| {
            if own.is_null() {
                serde_json::Value::Object(Default::default())
            } else {
                own
            }
        })
        .filter(serde_json::Value::is_object);
    if !asked.values.is_empty() || !asked.sets.is_empty() {
        let files = match values_files(&asked.values) {
            Ok(files) => files,
            Err(unread) => {
                findings.push(Finding::Stops {
                    what: unread,
                    fix: "-f and --values name a YAML file of chart values, as Helm's do.".into(),
                });
                return refuse(&findings, say);
            }
        };
        given.extend(files);
        for set in &asked.sets {
            match set_values(set) {
                // Helm lays every --set over every file, whatever the order.
                Ok(read) => given.push(read),
                Err(unread) => {
                    findings.push(Finding::Stops {
                        what: unread,
                        fix: "--set takes key=value as Helm's does: resilience.profile=ha, \
                              several split by commas."
                            .into(),
                    });
                    return refuse(&findings, say);
                }
            }
        }
        let Some(own) = own.as_ref() else {
            findings.push(Finding::Stops {
                what: "the deployment's own values could not be read, so what the values \
                       change cannot be shown"
                    .into(),
                fix: "Helm could not read the release's values, which only it holds: check \
                      that this account may read Secrets in the namespace, then run this \
                      again."
                    .into(),
            });
            return refuse(&findings, say);
        };
        let after = given
            .iter()
            .fold(own.clone(), |held, file| merged(&held, file));
        changes = super::changes(own, &after);
        findings.push(Finding::Fine(format!(
            "{} read: {} the deployment's own values",
            super::merged_from(asked),
            match changes.len() {
                0 => "it changes nothing in".to_string(),
                1 => "1 change to".to_string(),
                n => format!("{n} changes to"),
            }
        )));
    }
    let own_values = own_read.unwrap_or_default();
    let certificate = match certificate(machine, asked, &own_values).await {
        Ok((step, found)) => {
            findings.extend(found);
            step
        }
        Err(stops) => {
            findings.push(stops);
            return refuse(&findings, say);
        }
    };
    let renewing = certificate.as_ref().is_some_and(|step| step.new.is_some());

    // The new chart's defaults: its image, and what the values it is given
    // come to beneath the deployment's own and the person's.
    let chart_values = machine // S9: helm show values
        .run(
            "helm",
            &["show", "values", &asked.chart, "--version", &to.version],
        )
        .await
        .unwrap_or_default();
    // S9: kubectl get deployments; kubectl get statefulsets; kubectl get replicasets
    let running_listed = kubectl_json(machine, asked, WORKLOADS)
        .await
        .unwrap_or_default();
    let server_side = match applies_on_server(machine, asked, helm_version, &running_listed).await {
        Ok(server_side) => server_side,
        Err(stops) => {
            findings.push(stops);
            return refuse(&findings, say);
        }
    };
    let database = database_set(&running_listed);
    let defaults: serde_json::Value =
        serde_yaml::from_str(&super::document(&chart_values)).unwrap_or_default();
    let chart_has_counts = super::counts::chart_has_counts(&defaults);
    let upgraded_values = std::iter::once(own.clone().unwrap_or_default())
        .chain(given)
        .fold(defaults, |held, over| merged(&held, &over));
    let patroni_move = patroni_move(database.as_ref(), &upgraded_values);
    let jetstream = super::jetstream_in(&upgraded_values);

    match direction(&from, &to) {
        Direction::Down(stops) => {
            findings.push(stops);
            return refuse(&findings, say);
        }
        // Already there, and an upgrade at the same version is what moves
        // the address, renews the certificate, changes the values or adds
        // the standbys of a database half moved under Patroni: one
        // approved change.
        Direction::Current
            if asked.https
                || renewing
                || !changes.is_empty()
                || patroni_move.is_some_and(|moving| moving.finishing) =>
        {
            findings.push(Finding::Fine(format!(
                "{} is at {} already; this upgrade keeps it there and {}",
                asked.release,
                to.version,
                if asked.https {
                    "moves its address to https"
                } else if renewing {
                    "renews its certificate"
                } else if !changes.is_empty() {
                    "changes its values"
                } else {
                    "adds the standbys its database's move under Patroni left to add"
                }
            )))
        }
        Direction::Current => {
            for finding in &findings {
                say.say(&format!("{finding}"));
            }
            let values = if asked.values.is_empty() && asked.sets.is_empty() {
                String::new()
            } else {
                format!(
                    ", and {} change nothing in its values",
                    super::merged_from(asked)
                )
            };
            return Checked::Current(format!(
                "{} is at {} {} already{values}; nothing to do.",
                asked.release, to.name, to.version
            ));
        }
        Direction::Up => findings.push(Finding::Fine(format!(
            "{} is newer than the installed {}",
            to.version, from.version
        ))),
    }
    findings.push(skip_policy(&from, &to));
    findings.push(plugin_floors(&to));

    // The new chart's image, and the deployment's own where it names one.
    // Only `image` is read out of the deployment's values; the rest of them,
    // its enrolment code among them, is never kept or printed.
    let mut charts = image_in(&chart_values);
    // A published chart's tag is its appVersion: the commit both were built at.
    charts.tag = charts.tag.or_else(|| Some(to.app_version.clone()));
    let own_image = image_in(&own_values);
    let (to_image, pinned) = target_image(&charts, &own_image);
    findings.extend(pinned);

    let running = workloads(&running_listed);
    // S9: kubectl get pods
    let held_pods = kubectl_json(machine, asked, "pods")
        .await
        .map(|listed| pods(&listed))
        .unwrap_or_default();
    // Page checksums on a database made before they were on (ruling 1058):
    // said among the checks, with the guided step that turns them on.
    if let Some(set) = database.as_ref().filter(|set| set.replicas > 0) {
        findings.extend(checksums_finding(machine, asked, set, &held_pods).await);
    }
    let counted: serde_json::Value = serde_json::from_str(&running_listed).unwrap_or_default();
    // Leaving every standby behind while a plugin runs with shards or a
    // standby pod (step 3d): refused, naming them.
    if let Some(stops) = super::shards::finding(&counted, &upgraded_values) {
        findings.push(stops);
        return refuse(&findings, say);
    }
    // The book's partitions and each store's writer groups and databases
    // (step 3d): a lowering that would strand accounts or data, and a count
    // changed with the first start on a release that has them, are refused.
    let mut raised = Vec::new();
    if chart_has_counts {
        let runs = super::counts::running(&counted);
        let wanted = super::counts::wanted(&upgraded_values);
        if let Some(runs) = &runs {
            for store in super::counts::STORES {
                let from = runs.stores[store].groups;
                if let Some(to) = wanted.groups[store].filter(|to| *to > from) {
                    raised.push((store, from, to));
                }
            }
        }
        let held = match &runs {
            Some(runs) if runs.has_counts && super::counts::lowers(runs, &wanted) => {
                partitions_held(machine, asked, &held_pods).await
            }
            _ => super::counts::Held::default(),
        };
        findings.extend(super::counts::findings(
            &asked.release,
            true,
            runs.as_ref(),
            &wanted,
            &held,
        ));
        if stopped(&findings) {
            return refuse(&findings, say);
        }
    }
    for finding in &findings {
        say.say(&format!("{finding}"));
    }
    let https = asked
        .https
        .then(|| certificate.as_ref().map(|step| step.host.clone()))
        .flatten();
    Checked::Upgrade(Box::new(Plan {
        from_images: running_images(&running, &to_image),
        left_over: left_by_a_restart(&running, &held_pods),
        from,
        to,
        to_image,
        certificate,
        https,
        archive: archive_in(&own_values),
        changes,
        patroni_move,
        // Where Helm 4 applies on the server, a field another manager set
        // -- the database's replicas, scaled by first run or a restore --
        // is a conflict, and an upgrade that changes it is refused. The
        // chart is what says each count (it reads the database's live
        // one), as Helm 3's merge let it say: forced, as there. Only
        // there: on a release last merged client-side (one Helm 3
        // installed), Helm 4 merges client-side too, where the flag is an
        // error it reports after the hooks, leaving a failed revision.
        force_conflicts: server_side,
        raised,
        jetstream,
    }))
}

/// What the lake's and the book's members say of their partitions, each
/// from its own probe: asked only when a count that runs would go down.
async fn partitions_held(
    machine: &dyn Machine,
    asked: &Asked,
    held_pods: &[super::Pod],
) -> super::counts::Held {
    let mut held = super::counts::Held::default();
    for pod in held_pods {
        let Some(component) = pod.labels.get("meridian.dev/component") else {
            continue;
        };
        let Some((store, _)) = super::counts::store_and_group(component) else {
            continue;
        };
        // An older runtime takes `probe` for nothing and starts a second
        // copy of the store: never asked of one.
        if pod.phase != "Running" || pod.terminating || pod.job.is_some() || !pod.probes {
            continue;
        }
        // A group's members run the store's own container and binary.
        let arguments = crate::probe::exec_arguments(&asked.namespace, &pod.name, store);
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        // S9: kubectl exec
        let said = match machine.run("kubectl", &arguments).await {
            Ok(said) | Err(Failure::Said(said)) => said,
            Err(Failure::Missing(_)) => continue,
        };
        if let Some(probe) = crate::probe::first_json(&said) {
            held.read(component, &probe);
        }
    }
    held
}

/// Whether the brought database has page checksums, from the conductor's
/// probe: said only where they are off, with the step that turns them on,
/// or where it could not be read.
async fn checksums_finding(
    machine: &dyn Machine,
    asked: &Asked,
    set: &super::DatabaseSet,
    held_pods: &[super::Pod],
) -> Vec<Finding> {
    let Some(pod) = held_pods.iter().find(|pod| {
        pod.labels.get("meridian.dev/component").map(String::as_str) == Some("conductor")
            && pod.phase == "Running"
            && !pod.terminating
    }) else {
        return Vec::new();
    };
    // An older runtime takes `probe` for nothing and starts a second
    // conductor: never asked of one, and nothing said of checksums there.
    if !pod.probes {
        return Vec::new();
    }
    let arguments = crate::probe::exec_arguments(&asked.namespace, &pod.name, "conductor");
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    // S9: kubectl exec
    let said = match machine.run("kubectl", &arguments).await {
        Ok(said) => said,
        Err(Failure::Said(said)) => said,
        Err(missing) => missing.to_string(),
    };
    let Some(database) = crate::probe::first_json(&said)
        .as_ref()
        .and_then(|probe| crate::probe::database(probe).cloned())
    else {
        return vec![Finding::Unknown {
            what: format!("whether {}'s database has page checksums", set.name),
            why: "the conductor's probe did not say: its runtime may predate step 3b".into(),
        }];
    };
    crate::probe::integrity_hints(&database, true, &asked.namespace)
}

/// The certificate this upgrade looks after, if any, with what was found
/// about it. Issues a new one in memory where one is due; writes nothing.
async fn certificate(
    machine: &dyn Machine,
    asked: &Asked,
    own_values: &str,
) -> Result<(Option<CertificateStep>, Vec<Finding>), Finding> {
    use crate::authority::{date, needs, Needs};
    let Some(host) = certificate_host(asked, reached_in(own_values).as_ref())? else {
        return Ok((None, Vec::new()));
    };
    let Some(authority) = &asked.authority else {
        if asked.https {
            return Err(Finding::Stops {
                what: "this machine has no certificate authority to sign with".into(),
                fix: "`meridian up` on a name under .localhost makes one.".into(),
            });
        }
        return Ok((
            None,
            vec![Finding::Worth {
                what: format!("the certificate for {host} is not this machine's to renew"),
                why: "It was written by another machine, or before this one's authority was \
                      removed. `meridian upgrade-deployment --https` issues one from here."
                    .into(),
            }],
        ));
    };
    match needs(machine, authority, &asked.release, &asked.namespace, &host).await {
        Ok(Needs::Nothing { ends_s }) => Ok((
            Some(CertificateStep {
                host: host.clone(),
                new: None,
                kept_until_s: Some(ends_s),
            }),
            vec![Finding::Fine(format!(
                "the certificate for {host} serves until {}",
                date(ends_s)
            ))],
        )),
        Ok(Needs::New { leaf, why }) => Ok((
            Some(CertificateStep {
                host: host.clone(),
                new: Some((leaf, why.clone())),
                kept_until_s: None,
            }),
            vec![Finding::Fine(format!(
                "a certificate for {host} from this machine's authority is due: {why}"
            ))],
        )),
        Err(failed) => Err(Finding::Stops {
            what: format!("no certificate could be issued for {host}: {failed}"),
            fix: "`meridian authority` says where this machine's authority is.".into(),
        }),
    }
}

/// The release's workloads, and the ReplicaSets that say which of a
/// Deployment's pods are of its current template.
const WORKLOADS: &str = "deployments,statefulsets,replicasets";

/// What one poll of a wait reads of a release: its own `what`, as `kubectl
/// get` lists them, or that they could not be read and why. One not read is
/// never an empty list: a release with nothing listed has nothing left to
/// wait for, and the wait would call it done.
pub async fn listed_now(
    machine: &dyn Machine,
    namespace: &str,
    selector: &str,
    what: &str,
) -> Result<String, String> {
    machine
        .run(
            "kubectl",
            &["get", what, "-n", namespace, "-l", selector, "-o", "json"],
        )
        .await
        .map_err(|failed| format!("`kubectl get {what}` could not be read ({failed})"))
}

async fn kubectl_json(machine: &dyn Machine, asked: &Asked, what: &str) -> Result<String, String> {
    machine
        .run(
            "kubectl",
            &[
                "get",
                what,
                "-n",
                &asked.namespace,
                "-l",
                &asked.selector(),
                "-o",
                "json",
            ],
        )
        .await
        .map_err(|failed| failed.to_string())
}

/// How long the delete before an upgrade waits for JetStream's leftover
/// claims to go (item 191's review, finding 6). It runs only where the
/// JetStream set is not there, so a pod still using a claim is one of a
/// set deleted just before, terminating: the broker's pods are given
/// Kubernetes' default grace, 30 s (the chart sets none), all at once, and
/// a claim goes once its last pod is gone, its volume unmounted and the
/// claim's protection let go. Twice the grace bounds both.
pub const JETSTREAM_CLAIMS_GONE: &str = "60s";

/// The volume claims the broker's JetStream set left, deleted where that
/// set is not there ([`super::jetstream_claims_left`]; item 191): before
/// the upgrade, so a switch to `ha` starts JetStream afresh, and after it,
/// so a switch to `tolerant` leaves none -- a set deleted in the upgrade
/// that first gives it its retention policy, and a deployment that switched
/// before, keep theirs. Before the upgrade the delete waits until they are
/// gone ([`JETSTREAM_CLAIMS_GONE`]), so a set made by the upgrade never
/// finds one still going. What was deleted, said; an error where they
/// could not be listed, or were found and not deleted.
async fn jetstream_claims_deleted(
    machine: &dyn Machine,
    asked: &Asked,
    watch: &mut dyn Watch,
    wait: bool,
) -> Result<(), String> {
    // S9: kubectl get statefulsets; kubectl get persistentvolumeclaims
    let listed = kubectl_json(machine, asked, "statefulsets,persistentvolumeclaims")
        .await
        .map_err(|failed| {
            format!(
                "the broker's JetStream volumes left without its set could not be listed: {failed}"
            )
        })?;
    let left = super::jetstream_claims_left(&listed)?;
    if left.is_empty() {
        return Ok(());
    }
    let timeout = format!("--timeout={JETSTREAM_CLAIMS_GONE}");
    let mut arguments = vec![
        "delete",
        "pvc",
        "-n",
        asked.namespace.as_str(),
        "--ignore-not-found",
    ];
    if wait {
        arguments.extend(["--wait", timeout.as_str()]);
    } else {
        arguments.push("--wait=false");
    }
    arguments.extend(left.iter().map(String::as_str));
    // S9: kubectl delete persistentvolumeclaims
    machine.run("kubectl", &arguments).await.map_err(|failed| {
        format!(
            "the broker's JetStream volumes left without its set ({}) could not be deleted: \
             {failed}",
            left.join(", ")
        )
    })?;
    watch.say(&format!(
        "  deleted the broker's JetStream volumes left without its set ({}): JetStream starts \
         afresh when ha is taken again",
        left.join(", ")
    ));
    Ok(())
}

/// How often the cluster is asked while waiting.
pub struct Pace {
    pub poll: Duration,
    pub timeout: Duration,
}

/// Apply the plan, wait for it, clean up. What was done, or at which step it
/// stopped and what to do.
pub async fn apply(
    machine: &dyn Machine,
    asked: &Asked,
    plan: &Plan,
    pace: &Pace,
    watch: &mut dyn Watch,
) -> Result<Report, String> {
    let (release, namespace) = (asked.release.as_str(), asked.namespace.as_str());
    // Asked again here, before anything changes: the plan was shown and
    // approved since the checks, and a plugin launched meanwhile, or a
    // release Helm applied another way meanwhile, is one they never saw.
    let (_, helm_version) = helm(machine).await;
    // S9: kubectl get deployments; kubectl get statefulsets; kubectl get replicasets
    let workloads = kubectl_json(machine, asked, WORKLOADS)
        .await
        .unwrap_or_default();
    match applies_on_server(machine, asked, helm_version, &workloads).await {
        Ok(server_side) if server_side == plan.force_conflicts => {}
        Ok(_) => {
            return Err(format!(
                "how Helm last applied {release} changed after the checks, and this plan was \
                 made for the other way. Nothing was changed: run `meridian upgrade-deployment \
                 -n {namespace}` again."
            ))
        }
        Err(stops) => {
            return Err(format!(
                "this changed after the checks, and nothing was changed:\n{stops}"
            ))
        }
    }
    // Before, so a restart is counted from here and not from a pod's birth,
    // and a plugin pod made from here was made during the upgrade.
    // S9: kubectl get pods
    let before_pods = pods(
        &kubectl_json(machine, asked, "pods")
            .await
            .unwrap_or_default(),
    );
    let before = restarts(&before_pods);
    let before_names: BTreeSet<String> = before_pods.into_iter().map(|pod| pod.name).collect();

    // JetStream's volumes left by a set that is gone (item 191): a switch
    // to ha never starts on them. Where the upgrade brings the set, not
    // knowing they are gone stops it (item 191's review, finding 6);
    // otherwise it is said with what was not cleaned up.
    let mut not_cleaned_before = None;
    if let Err(failed) = jetstream_claims_deleted(machine, asked, watch, true).await {
        if plan.jetstream {
            return Err(format!(
                "{failed}\nThe upgrade gives the broker its JetStream set, which would start on \
                 them. Nothing else was changed."
            ));
        }
        not_cleaned_before = Some(failed);
    }

    // The certificate first, so the controller has it when the Ingress
    // names it.
    let mut certified = None;
    if let Some(step) = &plan.certificate {
        use crate::authority::Certified;
        certified = match (&step.new, step.kept_until_s) {
            (Some((leaf, why)), _) => {
                crate::authority::write_secret(machine, release, namespace, leaf)
                    .await
                    .map_err(|failed| format!("{failed}\nNothing else was changed."))?;
                let said = Certified::Issued {
                    ends_s: leaf.ends_s,
                    why: why.clone(),
                }
                .said(&step.host);
                watch.say(&said);
                Some(said)
            }
            (None, Some(ends_s)) => Some(Certified::Kept { ends_s }.said(&step.host)),
            (None, None) => None,
        };
    }

    let (revision, held_jobs, held_workloads, held_pods) = match plan.patroni_move {
        // The chart's two upgrades (its NOTES.txt), the second once the
        // first has rolled out by the same rules and member 0 is ready under
        // Patroni: one approval, both run here.
        Some(moving) if !moving.finishing => {
            watch.say(
                "The first of two upgrades: the database moves under Patroni, member 0 alone.",
            );
            let (first, ..) = upgrade_once(
                machine,
                asked,
                plan,
                pace,
                watch,
                plan.from.revision,
                " (1 of 2)",
            )
            .await
            .map_err(|failed| {
                format!(
                    "the first of the two upgrades stopped: {failed}\nThe second, which \
                             adds the database's {} standbys, was not run. Once member 0 is \
                             ready, `meridian upgrade-deployment {}` with the same values runs \
                             it: it finds the database under Patroni alone and adds them.",
                    moving.standbys,
                    crate::status::scope(release, namespace)
                )
            })?;
            watch.say(&format!(
                "Member 0 is ready under Patroni (revision {first}). The second upgrade, with \
                 the same chart and values, adds its {} standbys, which clone from it.",
                moving.standbys
            ));
            upgrade_once(machine, asked, plan, pace, watch, first, " (2 of 2)")
                .await
                .map_err(|failed| {
                    format!(
                        "the second of the two upgrades stopped: {failed}\nThe first stays \
                         applied: the database runs under Patroni, member 0 alone and serving. \
                         `meridian upgrade-deployment {}` with the same values adds its \
                         standbys.",
                        crate::status::scope(release, namespace)
                    )
                })?
        }
        _ => upgrade_once(machine, asked, plan, pace, watch, plan.from.revision, "").await?,
    };

    let mut report = Report {
        from: format!("{} {}", plan.to.name, plan.from.version),
        to: format!("{} {}", plan.to.name, plan.to.version),
        revision,
        migrated: migration(&held_jobs, revision)
            .filter(|job| job.state == JobState::Complete)
            .map(|job| job.name.clone()),
        components: held_workloads
            .iter()
            .map(|workload| {
                (
                    workload.component.clone(),
                    workload
                        .images
                        .values()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", "),
                    workload.ready,
                    workload.wanted,
                )
            })
            .collect(),
        restarted: restarted(&before, &held_pods, namespace),
        // Said, and never done: relaunching a plugin is the person's call.
        relaunch: to_relaunch(&held_pods, Some(&before_names)),
        certificate: certified,
        ..Report::default()
    };

    // Only finished Jobs of this release's earlier revisions, and only pods
    // left over from a restart, each found by its label. ReplicaSets are the
    // chart's revisionHistoryLimit's. And JetStream's volumes, where the
    // upgrade left ha and its set kept them (item 191).
    watch.begin(Step::Cleanup);
    let after = jetstream_claims_deleted(machine, asked, watch, false).await;
    for failed in not_cleaned_before.into_iter().chain(after.err()) {
        let said = format!(
            "{failed}. The upgrade itself is done; the next `meridian upgrade-deployment` \
             deletes them, before ha is taken again."
        );
        if !report.not_cleaned.contains(&said) {
            report.not_cleaned.push(said);
        }
    }
    let (finished, running) = leftovers(&held_jobs, revision);
    report.left = running;
    let dead = left_by_a_restart(&held_workloads, &held_pods);
    for (kind, names, done) in [
        ("job", finished, &mut report.cleaned),
        ("pod", dead, &mut report.removed),
    ] {
        if names.is_empty() {
            continue;
        }
        let mut arguments = vec!["delete", kind, "-n", namespace, "--ignore-not-found"];
        arguments.extend(names.iter().map(String::as_str));
        // S9: kubectl delete jobs; kubectl delete pods
        match machine.run("kubectl", &arguments).await {
            Ok(_) => *done = names,
            Err(failed) => report.not_cleaned.push(format!(
                "{failed}. The upgrade itself is done. They are left from earlier revisions \
                 and harm nothing ({}); the next `meridian upgrade-deployment` removes them.",
                names
                    .iter()
                    .map(|name| format!("{kind}/{name}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
    watch.end(Step::Cleanup, report.not_cleaned.is_empty());
    Ok(report)
}

/// The writer groups an upgrade raises, as a failed one says them: None
/// where it raises none.
fn raised_said(raised: &[(&str, u64, u64)]) -> Option<String> {
    let said: Vec<String> = raised
        .iter()
        .map(|(store, from, to)| format!("{store}.writerGroups from {from} to {to}"))
        .collect();
    (!said.is_empty()).then(|| said.join(" and "))
}

/// One `helm upgrade` of the plan, and the wait for its migration and every
/// workload by the rollout rules: the revision it made, and what was last
/// read of the release's Jobs, workloads and pods.
async fn upgrade_once(
    machine: &dyn Machine,
    asked: &Asked,
    plan: &Plan,
    pace: &Pace,
    watch: &mut dyn Watch,
    from_revision: u64,
    which: &str,
) -> Result<(u64, Vec<super::Job>, Vec<super::Workload>, Vec<super::Pod>), String> {
    let (release, namespace) = (asked.release.as_str(), asked.namespace.as_str());
    let arguments = super::helm_arguments(asked, plan);
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    watch.begin(Step::Apply);
    let applied = machine.run("helm", &arguments).await; // S9: helm upgrade
    watch.end(Step::Apply, applied.is_ok());
    // A return to the revision it was at would lower the writer groups this
    // upgrade raises: never suggested then (item 111). The second of two
    // upgrades starts from the first, which raised them already.
    let lowered_by_a_return = (from_revision == plan.from.revision)
        .then(|| raised_said(&plan.raised))
        .flatten();
    applied.map_err(|failed| {
        let scope = crate::status::scope(release, namespace);
        match &lowered_by_a_return {
            Some(raised) => format!(
                "helm refused the upgrade: {failed}\n`meridian status {scope}` shows the \
                 revision it left. This upgrade raises {raised}, so returning to revision \
                 {from_revision} would lower them again. Fix the cause and run this upgrade \
                 again."
            ),
            None => format!(
                "helm refused the upgrade: {failed}\n`meridian status {scope}` shows the \
                 revision it left; `meridian rollback-deployment {scope} --to-revision {}` \
                 returns it to the revision it was at.",
                from_revision
            ),
        }
    })?;
    let revision = self::release(machine, asked)
        .await
        .ok()
        .flatten()
        .map(|now| now.revision)
        .unwrap_or(from_revision + 1);
    watch.say(&format!(
        "Applied{which} as revision {revision}. Waiting for the migration, then every component \
         on its new template (up to {}).",
        asked.timeout
    ));

    watch.begin(Step::Migration);
    watch.begin(Step::Components);
    let deadline = Instant::now() + pace.timeout;
    let mut said_waiting = std::collections::BTreeSet::new();
    let (held_jobs, held_workloads, held_pods) = loop {
        let selector = asked.selector();
        let read = async {
            Ok::<_, String>((
                // S9: kubectl get jobs
                listed_now(machine, namespace, &selector, "jobs").await?,
                // S9: kubectl get deployments; kubectl get statefulsets; kubectl get replicasets
                listed_now(machine, namespace, &selector, WORKLOADS).await?,
                // S9: kubectl get pods
                listed_now(machine, namespace, &selector, "pods").await?,
            ))
        };
        let (held_jobs, held_workloads, held_pods) = match read.await {
            Ok((held_jobs, held_workloads, held_pods)) => (
                jobs(&held_jobs),
                workloads(&held_workloads),
                pods(&held_pods),
            ),
            // Not read is not done: asked again until the time runs out.
            Err(unread) if Instant::now() >= deadline => {
                watch.end(Step::Migration, false);
                watch.end(Step::Components, false);
                return Err(format!(
                    "after {}, can't tell whether every component is on its new template: \
                     {unread}.\nRevision {revision} is applied and nothing was rolled back. \
                     `meridian status {}` shows where each component is.",
                    asked.timeout,
                    crate::status::scope(release, namespace)
                ));
            }
            Err(_) => {
                tokio::time::sleep(pace.poll).await;
                continue;
            }
        };
        let now = progress(revision, &held_jobs, &held_workloads, &held_pods);
        watch.waiting(&now);
        // Said even when nothing else is waited for, so none goes unexplained.
        for pod in &now.left_over {
            let each = format!("pod/{pod}");
            if !said_waiting.contains(&each) {
                watch.say(&format!(
                    "  not waited for: {each}, left over from a restart; removed at the end"
                ));
                said_waiting.insert(each);
            }
        }
        if !now.migrating {
            watch.end(Step::Migration, now.failed.is_none());
        }

        if let Some(job) = now.failed {
            let scope = crate::status::scope(release, namespace);
            return Err(match &lowered_by_a_return {
                Some(raised) => format!(
                    "the migration, job/{job}, failed, and the components wait for it.\n\
                     Its log: `meridian logs migrate {scope}`.\n\
                     Revision {revision} stays applied. `meridian status {scope}` says the \
                     release's state. This upgrade raises {raised}, so returning to revision \
                     {from_revision} would lower them again. Fix the cause and run this upgrade \
                     again."
                ),
                None => format!(
                    "the migration, job/{job}, failed, and the components wait for it.\n\
                     Its log: `meridian logs migrate {scope}`.\n\
                     Revision {revision} stays applied. `meridian status {scope}` says the \
                     release's state; read the log before `meridian rollback-deployment \
                     {scope}`, since a migration that got part of the way may have changed what \
                     the older runtime would read."
                ),
            });
        }
        if now.waiting.is_empty() {
            watch.end(Step::Components, true);
            break (held_jobs, held_workloads, held_pods);
        }
        if Instant::now() >= deadline {
            watch.end(Step::Migration, false);
            watch.end(Step::Components, false);
            return Err(format!(
                "after {}, still waiting for:\n  - {}\nRevision {revision} is applied and \
                 nothing was rolled back. `meridian status {}` shows where each component \
                 is; run this again with a longer --timeout to keep waiting, since it is at \
                 {} already.",
                asked.timeout,
                now.waiting.join("\n  - "),
                crate::status::scope(release, namespace),
                plan.to.version
            ));
        }
        // Each said once, when it is first seen, not every poll.
        for each in now.waiting {
            if !said_waiting.contains(&each) {
                watch.say(&format!("  waiting: {each}"));
                said_waiting.insert(each);
            }
        }
        tokio::time::sleep(pace.poll).await;
    };
    Ok((revision, held_jobs, held_workloads, held_pods))
}

#[cfg(test)]
mod tests;
