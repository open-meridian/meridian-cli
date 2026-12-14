use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::json;

use super::run::{apply, check, Checked, Pace};
use super::watch::{render, Board, Log, Mark, Step};
use super::*;
use crate::doctor::{Answered, Failure, Machine};

/// A cluster and a Helm that answer from a script, each command in turn, the
/// last answer repeating. Every command asked is kept: what an upgrade that
/// was refused did not run is as much of the test as what it said.
#[derive(Default)]
pub(super) struct Stand {
    answers: Mutex<HashMap<String, VecDeque<Result<String, Failure>>>>,
    asked: Mutex<Vec<String>>,
}

impl Stand {
    pub(super) fn answering(self, command: &str, answer: Result<&str, &str>) -> Self {
        self.answers
            .lock()
            .expect("a test's own lock")
            .entry(command.to_string())
            .or_default()
            .push_back(
                answer
                    .map(String::from)
                    .map_err(|said| Failure::Said(said.to_string())),
            );
        self
    }

    /// One answer in place of whatever was scripted for it.
    fn instead(self, command: &str, answer: Result<&str, &str>) -> Self {
        self.answers
            .lock()
            .expect("a test's own lock")
            .remove(command);
        self.answering(command, answer)
    }

    pub(super) fn json(self, command: &str, answer: serde_json::Value) -> Self {
        self.answering(command, Ok(&answer.to_string()))
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("a test's own lock").clone()
    }

    fn changed_anything(&self) -> bool {
        self.asked().iter().any(|command| {
            command.starts_with("helm upgrade")
                || command.starts_with("helm rollback")
                || command.starts_with("kubectl delete")
        })
    }
}

#[async_trait::async_trait]
impl Machine for Stand {
    async fn run(&self, program: &str, arguments: &[&str]) -> Result<String, Failure> {
        let command = format!("{program} {}", arguments.join(" "));
        self.asked
            .lock()
            .expect("a test's own lock")
            .push(command.clone());
        let mut answers = self.answers.lock().expect("a test's own lock");
        let Some(queue) = answers.get_mut(&command) else {
            return Err(Failure::Said(format!("nothing scripted for `{command}`")));
        };
        if queue.len() > 1 {
            return queue.pop_front().expect("more than one");
        }
        queue
            .front()
            .cloned()
            .unwrap_or_else(|| Err(Failure::Said(format!("nothing left for `{command}`"))))
    }

    async fn fetch(&self, url: &str, _: &[(&str, &str)]) -> Result<Answered, String> {
        Err(format!("an upgrade fetches nothing, and asked for {url}"))
    }

    fn now_s(&self) -> u64 {
        0
    }

    /// Kept as the command and what kind of document it was given, never
    /// the document: a Secret's key is in it.
    async fn run_with_input(
        &self,
        program: &str,
        arguments: &[&str],
        input: &str,
    ) -> Result<String, Failure> {
        let kind = serde_json::from_str::<serde_json::Value>(input)
            .ok()
            .and_then(|document| document["kind"].as_str().map(String::from))
            .unwrap_or_default();
        self.asked
            .lock()
            .expect("a test's own lock")
            .push(format!("{program} {} <<{kind}", arguments.join(" ")));
        Ok(String::new())
    }
}

const CHART: &str = "oci://ghcr.io/open-meridian/charts/meridian-runtime";
const REPO: &str = "ghcr.io/open-meridian/meridian-runtime";
const LIST: &str = "helm list --namespace meridian --filter ^meridian$ --deployed --failed --pending --uninstalling -o json";
const SHOW_LATEST: &str = "helm show chart oci://ghcr.io/open-meridian/charts/meridian-runtime";
const SHOW_VALUES: &str =
    "helm show values oci://ghcr.io/open-meridian/charts/meridian-runtime --version 0.1.182";
const OWN_VALUES: &str = "helm get values meridian --namespace meridian -o json";
const WORKLOADS: &str = "kubectl get deployments,statefulsets,replicasets -n meridian -l app.kubernetes.io/instance=meridian -o json";
const PODS: &str = "kubectl get pods -n meridian -l app.kubernetes.io/instance=meridian -o json";
const JOBS: &str = "kubectl get jobs -n meridian -l app.kubernetes.io/instance=meridian -o json";
const NODES: &str = "kubectl get nodes -o json";
const SUMMARY: &str = "kubectl get --raw /api/v1/nodes/node-1/proxy/stats/summary";
const GIB: u64 = 1 << 30;
const UPGRADE: &str = "helm upgrade meridian oci://ghcr.io/open-meridian/charts/meridian-runtime --version 0.1.182 --namespace meridian --reset-then-reuse-values --timeout 10m";

pub(super) fn asked() -> Asked {
    Asked {
        release: "meridian".into(),
        namespace: "meridian".into(),
        chart: CHART.into(),
        chart_version: None,
        timeout: "10m".into(),
        https: false,
        authority: None,
        values: Vec::new(),
        sets: Vec::new(),
    }
}

pub(super) fn listed(revision: u64, status: &str, version: &str, app: &str) -> serde_json::Value {
    json!([{
        "name": "meridian", "namespace": "meridian", "revision": revision.to_string(),
        "status": status, "chart": format!("meridian-runtime-{version}"), "app_version": app
    }])
}

/// Helm 4 prints its pull on stdout, before the document.
fn shown(version: &str, app: &str) -> String {
    format!(
        "Pulled: ghcr.io/open-meridian/charts/meridian-runtime:{version}\n\
         Digest: sha256:60c78b\n\
         apiVersion: v2\nappVersion: {app}\nname: meridian-runtime\nversion: {version}\n"
    )
}

pub fn deployment(component: &str, tag: &str, ready: u64, updated: u64) -> serde_json::Value {
    json!({
        "kind": "Deployment",
        "metadata": { "name": format!("meridian-meridian-runtime-{component}"), "generation": 2,
                      "labels": { "meridian.dev/component": component } },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app.kubernetes.io/instance": "meridian",
                                           "meridian.dev/component": component } },
            "template": { "spec": { "containers": [ { "name": component, "image": format!("{REPO}:{tag}") } ] } }
        },
        "status": { "observedGeneration": 2, "replicas": 1, "updatedReplicas": updated,
                    "readyReplicas": ready, "availableReplicas": ready }
    })
}

fn database() -> serde_json::Value {
    json!({
        "kind": "StatefulSet",
        "metadata": { "name": "meridian-meridian-runtime-database", "generation": 1,
                      "labels": { "meridian.dev/component": "database" } },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app.kubernetes.io/instance": "meridian",
                                           "meridian.dev/component": "database" } },
            "template": { "spec": { "containers": [ { "name": "database", "image": "postgres:16-alpine" } ] } }
        },
        "status": { "observedGeneration": 1, "replicas": 1, "updatedReplicas": 1, "readyReplicas": 1,
                    "currentRevision": "db-1", "updateRevision": "db-1" }
    })
}

pub(super) fn items(items: Vec<serde_json::Value>) -> serde_json::Value {
    json!({ "items": items })
}

fn pod(name: &str, component: &str, image: &str, restarts: u64) -> serde_json::Value {
    json!({
        "metadata": { "name": name, "labels": { "app.kubernetes.io/instance": "meridian",
                                                "meridian.dev/component": component } },
        "spec": { "containers": [ { "name": component, "image": image } ] },
        "status": { "containerStatuses": [ {
            "name": component, "restartCount": restarts, "state": { "running": {} },
            "lastState": if restarts > 0 {
                json!({ "terminated": { "reason": "Error", "exitCode": 1 } })
            } else { json!({}) }
        } ] }
    })
}

pub(super) fn job(name: &str, state: Option<&str>) -> serde_json::Value {
    let conditions = match state {
        Some(kind) => json!([{ "type": kind, "status": "True" }]),
        None => json!([]),
    };
    json!({ "metadata": { "name": name }, "status": { "conditions": conditions } })
}

fn job_pod(job: &str, waiting: &str) -> serde_json::Value {
    json!({
        "metadata": { "name": format!("{job}-x7k"), "labels": { "app.kubernetes.io/instance": "meridian" },
                      "ownerReferences": [ { "kind": "Job", "name": job } ] },
        "spec": { "containers": [ { "name": "instrument", "image": format!("{REPO}:9c5d480") } ] },
        "status": { "initContainerStatuses": [ { "name": "conductor", "restartCount": 0,
                                                 "state": { "waiting": { "reason": waiting } } } ] }
    })
}

/// One node, under disk pressure or not.
fn nodes(pressure: bool) -> serde_json::Value {
    json!({ "items": [ {
        "metadata": { "name": "node-1" },
        "spec": if pressure {
            json!({ "taints": [ { "key": "node.kubernetes.io/disk-pressure", "effect": "NoSchedule" } ] })
        } else { json!({}) },
        "status": { "conditions": [
            { "type": "DiskPressure", "status": if pressure { "True" } else { "False" } }
        ] }
    } ] })
}

/// Its kubelet's summary: one disk, shared by the node and its images.
fn disk(free_gib: u64, capacity_gib: u64) -> serde_json::Value {
    let fs = json!({ "availableBytes": free_gib * GIB, "capacityBytes": capacity_gib * GIB });
    json!({ "node": { "fs": fs, "runtime": { "imageFs": fs } }, "pods": [] })
}

/// A healthy deployment of 0.1.180, answering every check.
pub(super) fn healthy() -> Stand {
    Stand::default()
        .answering("helm version --short", Ok("v3.16.2+g13654a5"))
        .answering("kubectl cluster-info", Ok("Kubernetes control plane is running"))
        .answering("kubectl auth can-i patch deployments -n meridian", Ok("yes"))
        .answering("kubectl auth can-i create jobs -n meridian", Ok("yes"))
        .answering("kubectl auth can-i delete jobs -n meridian", Ok("yes"))
        .json(NODES, nodes(false))
        .json(SUMMARY, disk(62, 98))
        // The release has no Secret that was ever applied on the server.
        .answering(SECRETS, Ok(""))
        .answering(SHOW_LATEST, Ok(&shown("0.1.182", "9c5d480")))
        .answering(
            SHOW_VALUES,
            Ok("# Everything a deployment needs\nimage:\n  repository: ghcr.io/open-meridian/meridian-runtime\n  tag: \"9c5d480\"\n"),
        )
        .json(
            OWN_VALUES,
            json!({ "deployment": { "id": "DEP-X", "enrolmentCode": "ENROL-DO-NOT-PRINT" },
                    "ingress": { "enabled": true, "host": "meridian.localhost" } }),
        )
}

// ── Checks ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_failed_release_is_refused_with_how_to_recover_and_nothing_is_changed() {
    let stand = healthy().json(LIST, listed(7, "failed", "0.1.180", "845bd06"));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    let said = said.join("\n");
    assert!(said.contains("stops"), "{said}");
    assert!(
        said.contains("`meridian rollback-deployment -n meridian` returns it"),
        "{said}"
    );
    assert!(said.contains("Nothing was changed"), "{said}");
    assert!(!stand.changed_anything(), "{:?}", stand.asked());
}

#[tokio::test]
async fn a_pending_release_says_another_operation_holds_it() {
    let stand = healthy().json(LIST, listed(8, "pending-upgrade", "0.1.180", "845bd06"));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    assert!(said.join("\n").contains("pending-upgrade"), "{said:?}");
    assert!(!stand.changed_anything());
}

#[tokio::test]
async fn no_release_names_the_command_that_installs_one() {
    let stand = healthy().json(LIST, json!([]));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    assert!(said.join("\n").contains("meridian up"), "{said:?}");
}

#[tokio::test]
async fn a_helm_without_reset_then_reuse_values_is_stopped_before_anything_is_read() {
    let stand = healthy()
        .instead("helm version --short", Ok("v3.12.3+g3a31588"))
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    assert!(said.join("\n").contains("3.14"), "{said:?}");
    assert!(!stand.asked().contains(&LIST.to_string()));
}

#[tokio::test]
async fn an_unreachable_cluster_is_one_finding() {
    let stand = healthy().instead("kubectl cluster-info", Err("connection refused"));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    let said = said.join("\n");
    assert!(said.contains("KUBECONFIG"), "{said}");
    assert!(
        !stand
            .asked()
            .iter()
            .any(|command| command.contains("can-i")),
        "{:?}",
        stand.asked()
    );
}

#[tokio::test]
async fn a_right_the_cluster_refuses_stops_it() {
    // kubectl answers "no" and exits 1.
    let stand = healthy()
        .instead("kubectl auth can-i delete jobs -n meridian", Err("no"))
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    assert!(said.join("\n").contains("may not delete jobs"), "{said:?}");
}

#[tokio::test]
async fn a_node_under_disk_pressure_refuses_it_before_the_release_is_read() {
    // Pulling the new images onto a node that is already evicting its pods
    // makes it worse, and the new pods would be scheduled nowhere.
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .instead(NODES, Ok(&nodes(true).to_string()));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    let said = said.join("\n");
    assert!(
        said.contains("stops    node node-1 is under disk pressure"),
        "{said}"
    );
    assert!(said.contains("pulls the new version's images"), "{said}");
    assert!(said.contains("taint to lift"), "{said}");
    assert!(said.contains("Nothing was changed"), "{said}");
    assert!(
        !stand.asked().contains(&LIST.to_string()),
        "{:?}",
        stand.asked()
    );
    assert!(
        !stand.asked().contains(&SUMMARY.to_string()),
        "{:?}",
        stand.asked()
    );
    assert!(!stand.changed_anything(), "{:?}", stand.asked());
}

#[tokio::test]
async fn low_free_disk_is_said_and_does_not_refuse_it() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .instead(SUMMARY, Ok(&disk(15, 98).to_string()));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Upgrade(_)), "{said:?}");
    let said = said.join("\n");
    assert!(
        said.contains("worth    node node-1 has 15.0 GiB of 98.0 GiB disk free (15%)"),
        "{said}"
    );
    assert!(said.contains("pulls the new version's images"), "{said}");
}

#[tokio::test]
async fn free_disk_it_may_not_read_is_unknown_and_does_not_refuse_it() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .instead(
            SUMMARY,
            Err("Error from server (Forbidden): nodes \"node-1\" is forbidden"),
        );
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Upgrade(_)), "{said:?}");
    let said = said.join("\n");
    assert!(said.contains("unknown  free disk on node node-1"), "{said}");
    assert!(said.contains("nodes/proxy"), "{said}");
    assert!(
        said.contains("ok       node node-1 is not under disk pressure"),
        "{said}"
    );
}

#[tokio::test]
async fn a_version_that_was_never_published_is_stopped() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .answering(
            &format!("{SHOW_LATEST} --version 0.1.999"),
            Err("Error: failed to perform \"FetchReference\": not found"),
        );
    let mut asked = asked();
    asked.chart_version = Some("0.1.999".into());
    let mut said = Vec::new();

    let checked = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    assert!(
        said.join("\n").contains("0.1.999 could not be found"),
        "{said:?}"
    );
    assert!(!stand.changed_anything());
}

#[tokio::test]
async fn a_downgrade_is_refused() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.182", "9c5d480"))
        .answering(
            &format!("{SHOW_LATEST} --version 0.1.180"),
            Ok(&shown("0.1.180", "845bd06")),
        );
    let mut asked = asked();
    asked.chart_version = Some("0.1.180".into());
    let mut said = Vec::new();

    let checked = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Refused));
    assert!(
        said.join("\n").contains("older than the installed"),
        "{said:?}"
    );
    assert!(!stand.changed_anything());
}

#[tokio::test]
async fn the_version_it_is_at_already_is_nothing_to_do() {
    let stand = healthy().json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"));
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    let Checked::Current(done) = checked else {
        panic!("not current: {said:?}");
    };
    assert!(done.contains("nothing to do"), "{done}");
    assert!(!stand.changed_anything());
}

#[tokio::test]
async fn another_chart_is_not_an_upgrade() {
    let stand = healthy().json(LIST, listed(7, "deployed", "0.1.180", "845bd06"));
    let mut asked = asked();
    asked.chart = "oci://example.com/charts/something-else".into();
    let stand = stand.answering(
        "helm show chart oci://example.com/charts/something-else",
        Ok("name: something-else\nversion: 9.0.0\n"),
    );
    let mut said = Vec::new();

    assert!(matches!(
        check(&stand, &asked, &mut |line: &str| said
            .push(line.to_string()))
        .await,
        Checked::Refused
    ));
    assert!(said.join("\n").contains("runs the chart meridian-runtime"));
}

#[tokio::test]
async fn the_unruled_checks_say_they_did_not_check_rather_than_passing() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(
            WORKLOADS,
            items(vec![deployment("street", "845bd06", 1, 1)]),
        );
    let mut said = Vec::new();

    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;

    assert!(matches!(checked, Checked::Upgrade(_)));
    let said = said.join("\n");
    assert!(said.contains("unknown  whether 0.1.180 to 0.1.182 is within the skip policy"));
    assert!(said.contains("unknown  whether every plugin runs on 0.1.182"));
}

#[tokio::test]
async fn the_plan_names_both_versions_and_both_images_and_never_the_values() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(
            WORKLOADS,
            items(vec![deployment("street", "845bd06", 1, 1), database()]),
        );
    let mut said = Vec::new();

    let Checked::Upgrade(plan) = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("refused: {said:?}");
    };
    let text = plan_text(&asked(), &plan);

    assert!(
        text.contains("from  meridian-runtime 0.1.180 (revision 7)"),
        "{text}"
    );
    assert!(text.contains(&format!("running {REPO}:845bd06")), "{text}");
    assert!(text.contains(&format!(
        "to    meridian-runtime 0.1.182, running {REPO}:9c5d480"
    )));
    // The database's own image is not the runtime's.
    assert!(!text.contains("postgres"), "{text}");
    assert!(text.contains("--reset-then-reuse-values"), "{text}");
    assert!(!text.contains("--reuse-values "), "{text}");
    assert!(!text.contains("--wait"), "{text}");
    let everything = format!("{}\n{text}", said.join("\n"));
    assert!(!everything.contains("ENROL-DO-NOT-PRINT"), "{everything}");
}

#[tokio::test]
async fn a_tag_the_deployment_pins_is_kept_and_said_before_anything_is_applied() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .instead(
            OWN_VALUES,
            Ok(
                &json!({ "deployment": { "enrolmentCode": "ENROL-DO-NOT-PRINT" },
                        "image": { "repository": REPO, "tag": "845bd06" } })
                .to_string(),
            ),
        )
        .json(WORKLOADS, items(vec![]));
    let mut said = Vec::new();

    let Checked::Upgrade(plan) = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("refused: {said:?}");
    };

    assert_eq!(plan.to_image, format!("{REPO}:845bd06"));
    let said = said.join("\n");
    assert!(said.contains("worth    this deployment's own values pin image.tag to 845bd06"));
    assert!(!said.contains("ENROL-DO-NOT-PRINT"));
}

#[tokio::test]
async fn the_archive_the_deployment_was_given_is_kept_and_said_and_never_set_again() {
    // `meridian up --archive /mnt/nas/meridian-archive` wrote pluginArchive.path
    // into the release's own values; --reset-then-reuse-values reapplies them
    // over the new chart's defaults, so the upgrade sets nothing of its own.
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .instead(
            OWN_VALUES,
            Ok(
                &json!({ "deployment": { "enrolmentCode": "ENROL-DO-NOT-PRINT" },
                        "pluginArchive": { "path": "/mnt/nas/meridian-archive" } })
                .to_string(),
            ),
        )
        .json(WORKLOADS, items(vec![]));
    let plan = planned(&stand).await;
    assert_eq!(
        plan.archive.as_deref(),
        Some("/mnt/nas/meridian-archive on the cluster's node")
    );
    let text = plan_text(&asked(), &plan);
    assert!(
        text.contains(
            "Its archive, /mnt/nas/meridian-archive on the cluster's node, is kept: the \
             deployment's own values carry it."
        ),
        "{text}"
    );
    let arguments = helm_arguments(&asked(), &plan);
    assert!(arguments.contains(&"--reset-then-reuse-values".to_string()));
    assert!(
        !arguments.iter().any(|each| each.contains("pluginArchive")),
        "{arguments:?}"
    );
    assert!(!text.contains("ENROL-DO-NOT-PRINT"), "{text}");

    // None given, none said.
    let plan = planned(
        &healthy()
            .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
            .json(WORKLOADS, items(vec![])),
    )
    .await;
    assert_eq!(plan.archive, None);
    assert!(!plan_text(&asked(), &plan).contains("archive"));
}

// ── -f/--values (ruled 2026-10-12) ───────────────────────────────────────

/// A values file of a test's own, removed when it is dropped.
struct ValuesFile(std::path::PathBuf);

impl ValuesFile {
    fn new(label: &str, text: &str) -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after 1970")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("meridian-values-{label}-{unique}.yaml"));
        std::fs::write(&path, text).expect("written");
        ValuesFile(path)
    }

    fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for ValuesFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn with_values(paths: &[String]) -> Asked {
    Asked {
        values: paths.to_vec(),
        ..asked()
    }
}

#[test]
fn a_values_file_merges_as_helm_merges_one_and_its_changes_are_paths() {
    let own = json!({ "deployment": { "id": "DEP-X", "enrolmentCode": "ENROL-DO-NOT-PRINT" },
                      "backup": { "keep": 14 }, "ingress": { "enabled": true } });
    let file = json!({ "backup": { "recipient": "age1xyz", "path": "/backups", "keep": 14 },
                       "ingress": null, "deployment": { "id": "DEP-Y" } });
    let after = merged(&own, &file);
    assert_eq!(
        after,
        json!({ "deployment": { "id": "DEP-Y", "enrolmentCode": "ENROL-DO-NOT-PRINT" },
                "backup": { "keep": 14, "recipient": "age1xyz", "path": "/backups" } })
    );
    let found: Vec<String> = changes(&own, &after)
        .iter()
        .map(|c| c.to_string())
        .collect();
    assert_eq!(
        found,
        [
            "backup.path: set",
            "backup.recipient: set",
            "deployment.id: changed",
            "ingress: removed",
        ]
    );
    assert!(changes(&own, &own).is_empty());
    // A mapping replaced by a value is that path changed.
    assert_eq!(
        changes(&json!({ "a": { "b": 1 } }), &json!({ "a": 2 })),
        [Change::Changed("a".into())]
    );
}

#[test]
fn a_values_file_is_yaml_a_mapping_or_nothing() {
    let empty = ValuesFile::new("empty", "# nothing yet\n");
    let list = ValuesFile::new("list", "- a\n- b\n");
    let broken = ValuesFile::new("broken", "backup: [\n");
    assert_eq!(values_files(&[empty.path()]).unwrap(), [json!({})]);
    assert!(values_files(&[list.path()])
        .unwrap_err()
        .contains("not a mapping"));
    assert!(values_files(&[broken.path()])
        .unwrap_err()
        .contains("not YAML"));
    let missing = "/nowhere/meridian-values.yaml".to_string();
    assert!(values_files(&[missing])
        .unwrap_err()
        .contains("could not be read"));
}

#[tokio::test]
async fn values_files_are_merged_their_changes_shown_by_path_and_given_to_helm() {
    let first = ValuesFile::new(
        "backup",
        "backup:\n  recipient: age1recipient\n  path: /Users/me/meridian-backups\n",
    );
    let second = ValuesFile::new(
        "code",
        "deployment:\n  enrolmentCode: ENROL-NEW-DO-NOT-PRINT\nbackup:\n  path: /Volumes/disk/backups\n",
    );
    let paths = [first.path(), second.path()];
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(WORKLOADS, items(vec![]));
    let asked = with_values(&paths);
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("refused: {said:?}");
    };
    let found: Vec<String> = plan.changes.iter().map(|c| c.to_string()).collect();
    assert_eq!(found, ["backup: set", "deployment.enrolmentCode: changed"]);
    let text = plan_text(&asked, &plan);
    assert!(
        text.contains(&format!(
            "Its values, with {}, {} merged over them (values not shown):\n    backup: set\n    \
             deployment.enrolmentCode: changed\n",
            paths[0], paths[1]
        )),
        "{text}"
    );
    let arguments = helm_arguments(&asked, &plan);
    let at = arguments
        .iter()
        .position(|each| each == "--reset-then-reuse-values")
        .expect("reset then reuse");
    let files: Vec<&str> = arguments[at..].iter().map(String::as_str).collect();
    assert!(
        files
            .windows(4)
            .any(|w| w == ["-f", &paths[0], "-f", &paths[1]]),
        "{arguments:?}"
    );
    let everything = format!("{}\n{text}", said.join("\n"));
    for secret in [
        "ENROL-DO-NOT-PRINT",
        "ENROL-NEW-DO-NOT-PRINT",
        "age1recipient",
        "/Volumes/disk",
    ] {
        assert!(!everything.contains(secret), "{secret}: {everything}");
    }
    assert!(said
        .join("\n")
        .contains("2 changes to the deployment's own values"));
    assert!(!stand.changed_anything());
}

#[tokio::test]
async fn at_the_version_it_is_at_a_values_file_that_changes_something_is_an_upgrade() {
    let file = ValuesFile::new("keep", "backup:\n  keep: 30\n");
    let stand = healthy()
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(WORKLOADS, items(vec![]));
    let asked = with_values(&[file.path()]);
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("not an upgrade: {said:?}");
    };
    assert_eq!(plan.changes, [Change::Set("backup".into())]);
    assert!(said.join("\n").contains(
        "meridian is at 0.1.182 already; this upgrade keeps it there and changes its values"
    ));

    // One saying what the deployment says already changes nothing: nothing
    // to do.
    let same = ValuesFile::new("same", "deployment:\n  id: DEP-X\n");
    let checked = check(&stand, &with_values(&[same.path()]), &mut |_: &str| {}).await;
    assert!(matches!(checked, Checked::Current(_)));
}

#[tokio::test]
async fn a_values_file_that_cannot_be_read_stops_it_with_nothing_changed() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(WORKLOADS, items(vec![]));
    let mut said = Vec::new();
    let checked = check(
        &stand,
        &with_values(&["/nowhere/values.yaml".to_string()]),
        &mut |line: &str| said.push(line.to_string()),
    )
    .await;
    assert!(matches!(checked, Checked::Refused));
    let said = said.join("\n");
    assert!(
        said.contains("the values file /nowhere/values.yaml could not be read"),
        "{said}"
    );
    assert!(said.contains("Nothing was changed."), "{said}");
    assert!(!stand.changed_anything());

    // Nor are the files shown against values it could not read.
    let file = ValuesFile::new("unread", "backup:\n  keep: 30\n");
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .instead(OWN_VALUES, Err("Error: release: not found"));
    let mut said = Vec::new();
    let checked = check(&stand, &with_values(&[file.path()]), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;
    assert!(matches!(checked, Checked::Refused), "{said:?}");
    assert!(said
        .join("\n")
        .contains("the deployment's own values could not be read"));
}

#[test]
fn an_archive_is_a_path_a_claim_or_a_bucket_and_an_empty_one_is_none() {
    assert_eq!(archive_in("{}"), None);
    assert_eq!(
        archive_in(r#"{"pluginArchive": {"path": "", "size": "100Gi"}}"#),
        None
    );
    assert_eq!(
        archive_in(r#"{"pluginArchive": {"existingClaim": "nas"}}"#).as_deref(),
        Some("the claim nas")
    );
    assert_eq!(
        archive_in(r#"{"pluginArchive": {"bucket": "s3://firm-archive"}}"#).as_deref(),
        Some("s3://firm-archive")
    );
}

// ── Applying and waiting ─────────────────────────────────────────────────

fn pace() -> Pace {
    Pace {
        poll: Duration::ZERO,
        timeout: Duration::from_secs(60),
    }
}

pub(super) async fn planned(stand: &Stand) -> Plan {
    let mut said = Vec::new();
    match check(stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    {
        Checked::Upgrade(plan) => *plan,
        _ => panic!("refused: {said:?}"),
    }
}

/// 0.1.180 to 0.1.182 as it went on 2026-09-28: the conductor and the
/// launcher each restarted once, and two finished Jobs from earlier
/// revisions were left behind.
fn upgrading() -> Stand {
    let old = |component| deployment(component, "845bd06", 1, 1);
    let new = |component| deployment(component, "9c5d480", 1, 1);
    let before = || {
        items(vec![
            pod("conductor-old", "conductor", &format!("{REPO}:845bd06"), 0),
            pod("launcher-old", "launcher", &format!("{REPO}:845bd06"), 0),
            pod("database-0", "database", "postgres:16-alpine", 2),
        ])
    };
    healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        // Read for the plan, again before the upgrade, then while waiting:
        // mid-rollout, then done.
        .json(WORKLOADS, items(vec![old("conductor"), old("launcher"), database()]))
        .json(WORKLOADS, items(vec![old("conductor"), old("launcher"), database()]))
        .json(
            WORKLOADS,
            items(vec![
                deployment("conductor", "9c5d480", 0, 1),
                new("launcher"),
                database(),
            ]),
        )
        .json(WORKLOADS, items(vec![new("conductor"), new("launcher"), database()]))
        // Read for the plan, then before the upgrade, then while waiting.
        .json(PODS, before())
        .json(PODS, before())
        .json(
            PODS,
            items(vec![
                pod("conductor-new", "conductor", &format!("{REPO}:9c5d480"), 0),
                pod("launcher-new", "launcher", &format!("{REPO}:9c5d480"), 1),
                pod("database-0", "database", "postgres:16-alpine", 2),
                job_pod("meridian-meridian-runtime-migrate-8", "PodInitializing"),
            ]),
        )
        .json(
            PODS,
            items(vec![
                pod("conductor-new", "conductor", &format!("{REPO}:9c5d480"), 1),
                pod("launcher-new", "launcher", &format!("{REPO}:9c5d480"), 1),
                pod("database-0", "database", "postgres:16-alpine", 2),
            ]),
        )
        .json(
            JOBS,
            items(vec![
                job("meridian-meridian-runtime-key", Some("Complete")),
                job("meridian-meridian-runtime-migrate-6", Some("Complete")),
                job("meridian-meridian-runtime-migrate-7", Some("Complete")),
                job("meridian-meridian-runtime-first-run-6", Some("Failed")),
                job("meridian-meridian-runtime-migrate-8", None),
            ]),
        )
        .json(
            JOBS,
            items(vec![
                job("meridian-meridian-runtime-key", Some("Complete")),
                job("meridian-meridian-runtime-migrate-6", Some("Complete")),
                job("meridian-meridian-runtime-migrate-7", Some("Complete")),
                job("meridian-meridian-runtime-first-run-6", Some("Failed")),
                job("meridian-meridian-runtime-migrate-8", Some("Complete")),
            ]),
        )
        .answering(UPGRADE, Ok("Release \"meridian\" has been upgraded. Happy Helming!"))
        .answering(
            "kubectl delete job -n meridian --ignore-not-found meridian-meridian-runtime-migrate-6 meridian-meridian-runtime-migrate-7 meridian-meridian-runtime-first-run-6",
            Ok("job.batch \"meridian-meridian-runtime-migrate-6\" deleted"),
        )
}

#[tokio::test]
async fn an_upgrade_waits_for_its_migration_and_every_component_then_cleans_up() {
    let stand = upgrading();
    let plan = planned(&stand).await;
    let mut said = Vec::new();

    let report = apply(&stand, &asked(), &plan, &pace(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    .unwrap_or_else(|failed| panic!("{failed}\n{said:?}"));

    let asked_for = stand.asked();
    assert!(asked_for.contains(&UPGRADE.to_string()), "{asked_for:#?}");
    assert!(
        !asked_for.iter().any(|command| command.contains("--wait")),
        "{asked_for:#?}"
    );
    // It waited: the migration and the conductor, then nothing.
    let said = said.join("\n");
    assert!(said.contains("waiting: the migration, job/meridian-meridian-runtime-migrate-8: conductor PodInitializing"), "{said}");
    assert!(
        said.contains("waiting: deployment/meridian-meridian-runtime-conductor: 0 of 1 ready"),
        "{said}"
    );

    assert_eq!(report.revision, 8);
    assert_eq!(
        report.migrated.as_deref(),
        Some("meridian-meridian-runtime-migrate-8")
    );
    // Earlier revisions' finished Jobs only: not the key Job, which is kept
    // for its log, and not this revision's migration.
    assert_eq!(
        report.cleaned,
        [
            "meridian-meridian-runtime-migrate-6",
            "meridian-meridian-runtime-migrate-7",
            "meridian-meridian-runtime-first-run-6"
        ]
    );
    // Restarts during the upgrade, and not the database's from before it.
    assert_eq!(report.restarted.len(), 2, "{:?}", report.restarted);
    assert!(report.restarted[0]
        .contains("pod/conductor-new conductor: restarted 1 time(s), last Error, exit 1"));
    assert!(report
        .restarted
        .iter()
        .all(|each| !each.contains("database")));

    let text = report_text(&asked(), &report);
    assert!(
        text.contains("meridian-runtime 0.1.180 -> meridian-runtime 0.1.182, now revision 8"),
        "{text}"
    );
    assert!(
        text.contains(&format!("conductor  1/1  {REPO}:9c5d480")),
        "{text}"
    );
    assert!(text.contains("worth knowing, not a failure"), "{text}");
    assert!(text.contains("--previous"), "{text}");
    assert!(!text.contains("ENROL-DO-NOT-PRINT"), "{text}");
}

#[tokio::test]
async fn a_failed_migration_says_where_its_log_is_and_cleans_up_nothing() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(
            WORKLOADS,
            items(vec![deployment("street", "845bd06", 1, 1)]),
        )
        .json(PODS, items(vec![]))
        .json(
            JOBS,
            items(vec![
                job("meridian-meridian-runtime-migrate-7", Some("Complete")),
                job("meridian-meridian-runtime-migrate-8", Some("Failed")),
            ]),
        )
        .answering(UPGRADE, Ok("upgraded"));
    let plan = planned(&stand).await;
    let mut said = Vec::new();

    let failed = apply(&stand, &asked(), &plan, &pace(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    .expect_err("a failed migration is a failed upgrade");

    assert!(
        failed.contains("job/meridian-meridian-runtime-migrate-8, failed")
            && failed.contains("Its log: `meridian logs migrate -n meridian`"),
        "{failed}"
    );
    assert!(!stand
        .asked()
        .iter()
        .any(|command| command.starts_with("kubectl delete")));
}

#[tokio::test]
async fn a_timeout_says_what_is_still_waited_for() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(WORKLOADS, items(vec![deployment("street", "845bd06", 1, 1)]))
        .json(WORKLOADS, items(vec![deployment("street", "9c5d480", 0, 1)]))
        .json(
            PODS,
            items(vec![json!({
                "metadata": { "name": "street-new", "labels": { "app.kubernetes.io/instance": "meridian",
                                                                "meridian.dev/component": "street" } },
                "spec": { "containers": [ { "name": "street", "image": format!("{REPO}:9c5d480") } ] },
                "status": { "containerStatuses": [ { "name": "street", "restartCount": 4,
                    "state": { "waiting": { "reason": "CrashLoopBackOff" } } } ] }
            })]),
        )
        .json(JOBS, items(vec![job("meridian-meridian-runtime-migrate-8", Some("Complete"))]))
        .answering(UPGRADE, Ok("upgraded"));
    let plan = planned(&stand).await;
    let pace = Pace {
        poll: Duration::ZERO,
        timeout: Duration::ZERO,
    };
    let mut said = Vec::new();

    let failed = apply(&stand, &asked(), &plan, &pace, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    .expect_err("it never became ready");

    assert!(failed.contains("after 10m, still waiting for"), "{failed}");
    assert!(
        failed.contains("deployment/meridian-meridian-runtime-street: 0 of 1 ready; pod/street-new street CrashLoopBackOff"),
        "{failed}"
    );
    assert!(failed.contains("nothing was rolled back"), "{failed}");
}

#[tokio::test]
async fn helm_refusing_says_how_to_get_back() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(WORKLOADS, items(vec![]))
        .json(PODS, items(vec![]))
        .answering(UPGRADE, Err("Error: UPGRADE FAILED: cannot patch"));
    let plan = planned(&stand).await;
    let mut said = Vec::new();

    let failed = apply(&stand, &asked(), &plan, &pace(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    .expect_err("helm refused");

    assert!(
        failed.contains("`meridian rollback-deployment -n meridian --to-revision 7`"),
        "{failed}"
    );
    assert!(failed.contains("revision 7"), "{failed}");
}

#[tokio::test]
async fn a_failed_raise_never_suggests_the_return_that_would_lower_it() {
    // Writer groups in ha are raise-only (item 111): returning to the
    // revision before a raise would lower them.
    let stand = healthy()
        .instead(SHOW_VALUES, Ok(COUNTED_VALUES))
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(
            WORKLOADS,
            items(vec![
                store("bor", &[("MERIDIAN_BOR_PARTITIONS", "1")]),
                store("lake", &[("MERIDIAN_WRITER_GROUPS", "2")]),
            ]),
        )
        .json(PODS, items(vec![]));
    let raising = setting(&["lake.writerGroups=3"]);
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &raising, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("refused: {said:?}");
    };
    assert_eq!(plan.raised, vec![("lake", 2, 3)]);

    // helm refuses it: nothing is scripted for its upgrade.
    let failed = apply(&stand, &raising, &plan, &pace(), &mut |_: &str| {})
        .await
        .expect_err("helm refused");
    assert!(failed.starts_with("helm refused the upgrade"), "{failed}");
    assert!(!failed.contains("meridian rollback-deployment"), "{failed}");
    assert!(
        failed.contains(
            "This upgrade raises lake.writerGroups from 2 to 3, so returning to revision 7 \
             would lower them again. Fix the cause and run this upgrade again."
        ),
        "{failed}"
    );

    // Its migration fails.
    let migrating = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(WORKLOADS, items(vec![]))
        .json(PODS, items(vec![]))
        .json(
            JOBS,
            items(vec![job(
                "meridian-meridian-runtime-migrate-8",
                Some("Failed"),
            )]),
        )
        .answering(UPGRADE, Ok("upgraded"));
    let mut plan = planned(&migrating).await;
    plan.raised = vec![("lake", 2, 3), ("bor", 1, 2)];
    let failed = apply(&migrating, &asked(), &plan, &pace(), &mut |_: &str| {})
        .await
        .expect_err("a failed migration is a failed upgrade");
    assert!(
        failed.contains("job/meridian-meridian-runtime-migrate-8, failed"),
        "{failed}"
    );
    assert!(!failed.contains("meridian rollback-deployment"), "{failed}");
    assert!(
        failed.contains(
            "This upgrade raises lake.writerGroups from 2 to 3 and bor.writerGroups from 1 to \
             2, so returning to revision 7 would lower them again. Fix the cause and run this \
             upgrade again."
        ),
        "{failed}"
    );

    // An upgrade that raises none still says how to get back.
    let stand = healthy()
        .instead(SHOW_VALUES, Ok(COUNTED_VALUES))
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(
            WORKLOADS,
            items(vec![
                store("bor", &[("MERIDIAN_BOR_PARTITIONS", "1")]),
                store("lake", &[("MERIDIAN_WRITER_GROUPS", "2")]),
            ]),
        )
        .json(PODS, items(vec![]));
    let keeping = setting(&["lake.writerGroups=2"]);
    let Checked::Upgrade(plan) = check(&stand, &keeping, &mut |_: &str| {}).await else {
        panic!("refused");
    };
    assert!(plan.raised.is_empty());
    let failed = apply(&stand, &keeping, &plan, &pace(), &mut |_: &str| {})
        .await
        .expect_err("helm refused");
    assert!(
        failed.contains("`meridian rollback-deployment -n meridian --to-revision 7`"),
        "{failed}"
    );
}

// ── What is read ─────────────────────────────────────────────────────────

#[test]
fn a_timeout_is_a_duration_as_helm_writes_one() {
    assert_eq!(duration("10m"), Some(Duration::from_secs(600)));
    assert_eq!(duration("90s"), Some(Duration::from_secs(90)));
    assert_eq!(duration("1h30m"), Some(Duration::from_secs(5400)));
    for refused in ["600", "", "10x", "m", "0s"] {
        assert_eq!(duration(refused), None, "{refused}");
    }
}

#[test]
fn helm_3_and_helm_4_state_a_revision_differently_and_both_are_read() {
    let three = r#"[{"name":"meridian","revision":"7","status":"deployed","chart":"meridian-runtime-0.1.180","app_version":"845bd06"}]"#;
    let four = r#"[{"name":"meridian","revision":7,"status":"deployed","chart":"meridian-runtime-0.1.180-rc.1","app_version":"845bd06"}]"#;

    let three = installed(three, "meridian").unwrap().unwrap();
    let four = installed(four, "meridian").unwrap().unwrap();

    assert_eq!(
        (three.revision, three.chart.as_str(), three.version.as_str()),
        (7, "meridian-runtime", "0.1.180")
    );
    assert_eq!((four.revision, four.version.as_str()), (7, "0.1.180-rc.1"));
    assert_eq!(installed("[]", "meridian"), Ok(None));
    assert_eq!(
        installed(r#"[{"name":"meridian-2","revision":1}]"#, "meridian"),
        Ok(None)
    );
}

#[test]
fn a_tag_yaml_reads_as_a_number_is_a_tag_all_the_same() {
    let chart = chart_of("name: meridian-runtime\nversion: 0.1.99\nappVersion: 1896148\n").unwrap();
    assert_eq!(chart.app_version, "1896148");
    assert_eq!(
        image_in("image:\n  repository: r\n  tag: 1896148\n")
            .tag
            .as_deref(),
        Some("1896148")
    );
}

#[test]
fn only_the_image_is_kept_from_the_deployments_own_values() {
    let own = image_in(r#"{"deployment":{"enrolmentCode":"ENROL-DO-NOT-PRINT"}}"#);
    assert_eq!(own, Image::default());
    assert!(!format!("{own:?}").contains("ENROL"));
}

#[test]
fn only_finished_jobs_of_earlier_revisions_are_left_over() {
    let held = jobs(
        &items(vec![
            job("m-key", Some("Complete")),
            job("m-migrate-7", Some("Complete")),
            job("m-first-run-7", None),
            job("m-migrate-8", Some("Failed")),
            job("m-settings-key-6", Some("Failed")),
        ])
        .to_string(),
    );

    let (finished, running) = leftovers(&held, 8);

    assert_eq!(finished, ["m-migrate-7", "m-settings-key-6"]);
    assert_eq!(running, ["m-first-run-7"]);
}

#[test]
fn a_statefulset_mid_update_is_not_rolled_out() {
    let mut set = database();
    set["status"]["updateRevision"] = json!("db-2");
    let held = workloads(&items(vec![set]).to_string());
    assert_eq!(
        held[0].unfinished.as_deref(),
        Some("its update has not finished")
    );
    assert_eq!(
        held[0].name,
        "statefulset/meridian-meridian-runtime-database"
    );
}

#[test]
fn a_pod_on_the_old_image_is_waited_for_after_its_rollout_says_done() {
    let held = workloads(&items(vec![deployment("street", "9c5d480", 1, 1)]).to_string());
    let running = pods(
        &items(vec![
            pod("street-new", "street", &format!("{REPO}:9c5d480"), 0),
            pod("street-old", "street", &format!("{REPO}:845bd06"), 0),
        ])
        .to_string(),
    );

    let now = progress(8, &[], &held, &running);

    assert_eq!(
        now.waiting,
        [format!(
            "deployment/meridian-meridian-runtime-street: pod/street-old still runs {REPO}:845bd06"
        )]
    );
}

// ── Pods left over from a restart ────────────────────────────────────────

/// A Deployment at a template revision, as Kubernetes annotates it.
fn at_revision(mut workload: serde_json::Value, revision: &str) -> serde_json::Value {
    workload["metadata"]["annotations"] = json!({ "deployment.kubernetes.io/revision": revision });
    workload
}

/// One of a Deployment's ReplicaSets, `<deployment>-<hash>`, at a revision.
fn replica_set(deployment: &str, hash: &str, revision: &str) -> serde_json::Value {
    json!({
        "kind": "ReplicaSet",
        "metadata": { "name": format!("{deployment}-{hash}"),
                      "annotations": { "deployment.kubernetes.io/revision": revision },
                      "ownerReferences": [ { "kind": "Deployment", "name": deployment } ] }
    })
}

/// A pod made by a ReplicaSet, in a phase.
fn made_by(mut pod: serde_json::Value, set: &str, phase: &str) -> serde_json::Value {
    pod["metadata"]["ownerReferences"] = json!([{ "kind": "ReplicaSet", "name": set }]);
    pod["status"]["phase"] = json!(phase);
    pod
}

const STREET: &str = "meridian-meridian-runtime-street";
const PLUGIN: &str = "meridian-meridian-runtime-plugin-ref";

/// A plugin the launcher launched: its Deployment carries the release's
/// labels, as the chart's plugin template gives every one.
fn plugin(tag: &str) -> serde_json::Value {
    let labels = json!({ "app.kubernetes.io/instance": "meridian",
                         "meridian.dev/component": "sidecar", "meridian.dev/instance": "ref",
                         "meridian.dev/launched": "true" });
    json!({
        "kind": "Deployment",
        "metadata": { "name": PLUGIN, "generation": 1, "labels": labels,
                      "annotations": { "deployment.kubernetes.io/revision": "2" } },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app.kubernetes.io/instance": "meridian",
                                           "meridian.dev/instance": "ref" } },
            "template": { "spec": { "containers": [
                { "name": "sidecar", "image": format!("{REPO}:{tag}") },
                { "name": "plugin", "image": "ghcr.io/example/ref-plugin:0.1.0" } ] } }
        },
        "status": { "observedGeneration": 1, "replicas": 1, "updatedReplicas": 1,
                    "readyReplicas": 1, "availableReplicas": 1 }
    })
}

fn plugin_pod(name: &str, tag: &str) -> serde_json::Value {
    json!({
        "metadata": { "name": name, "labels": { "app.kubernetes.io/instance": "meridian",
                                                "meridian.dev/component": "sidecar",
                                                "meridian.dev/instance": "ref" } },
        "spec": { "containers": [ { "name": "sidecar", "image": format!("{REPO}:{tag}") },
                                  { "name": "plugin", "image": "ghcr.io/example/ref-plugin:0.1.0" } ] },
        "status": { "containerStatuses": [] }
    })
}

/// 0.1.180 to 0.1.182 on a cluster whose node restarted before it: the
/// street and a launched plugin each left a pod `Failed` or `Succeeded`, on
/// an image two releases old, from a ReplicaSet since replaced.
fn restarted_before_the_upgrade() -> Stand {
    let street = |hash: &str, suffix: &str, tag: &str, phase: &str| {
        made_by(
            pod(
                &format!("{STREET}-{hash}-{suffix}"),
                "street",
                &format!("{REPO}:{tag}"),
                0,
            ),
            &format!("{STREET}-{hash}"),
            phase,
        )
    };
    let dead_plugin = made_by(
        plugin_pod(&format!("{PLUGIN}-7a1-dead"), "461c0a3"),
        &format!("{PLUGIN}-7a1"),
        "Succeeded",
    );
    let plugin_now = made_by(
        plugin_pod(&format!("{PLUGIN}-8b2-live"), "845bd06"),
        &format!("{PLUGIN}-8b2"),
        "Running",
    );
    let before = items(vec![
        street("6c7", "live", "845bd06", "Running"),
        street("5f6", "dead", "461c0a3", "Failed"),
        dead_plugin.clone(),
        plugin_now.clone(),
    ]);
    let sets = vec![
        replica_set(STREET, "5f6", "1"),
        replica_set(STREET, "6c7", "2"),
        replica_set(PLUGIN, "7a1", "1"),
        replica_set(PLUGIN, "8b2", "2"),
    ];
    let listed_before = [
        vec![
            at_revision(deployment("street", "845bd06", 1, 1), "2"),
            plugin("845bd06"),
        ],
        sets.clone(),
    ]
    .concat();
    let listed_after = [
        vec![
            at_revision(deployment("street", "9c5d480", 1, 1), "3"),
            plugin("845bd06"),
            replica_set(STREET, "9d8", "3"),
        ],
        sets,
    ]
    .concat();
    healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(WORKLOADS, items(listed_before))
        .json(WORKLOADS, items(listed_after))
        .json(PODS, before.clone())
        .json(PODS, before)
        .json(
            PODS,
            items(vec![
                street("9d8", "live", "9c5d480", "Running"),
                // Of the current ReplicaSet, on the new image: stopped, and
                // kept for what it says, since it is not left over.
                street("9d8", "evicted", "9c5d480", "Failed"),
                street("5f6", "dead", "461c0a3", "Failed"),
                dead_plugin,
                plugin_now,
            ]),
        )
        .json(JOBS, items(vec![job("meridian-meridian-runtime-migrate-8", Some("Complete"))]))
        .answering(UPGRADE, Ok("upgraded"))
        .answering(
            &format!(
                "kubectl delete pod -n meridian --ignore-not-found {STREET}-5f6-dead {PLUGIN}-7a1-dead"
            ),
            Ok("pod deleted"),
        )
}

#[tokio::test]
async fn pods_left_over_from_a_restart_are_not_waited_for_and_are_removed() {
    let stand = restarted_before_the_upgrade();
    let plan = planned(&stand).await;
    let plan_said = plan_text(&asked(), &plan);
    let mut said = Vec::new();

    // Before, the wait counted them, and they never change: it waited out
    // its timeout. A pace with none shows it no longer waits at all.
    let report = apply(
        &stand,
        &asked(),
        &plan,
        &Pace {
            poll: Duration::ZERO,
            timeout: Duration::ZERO,
        },
        &mut |line: &str| said.push(line.to_string()),
    )
    .await
    .unwrap_or_else(|failed| panic!("{failed}\n{said:?}"));

    let dead = [format!("{STREET}-5f6-dead"), format!("{PLUGIN}-7a1-dead")];
    // In the plan the person approves, so the approval covers removing them.
    assert_eq!(plan.left_over, dead);
    assert!(
        plan_said.contains("Then it will remove 2 pods left over from a restart"),
        "{plan_said}"
    );
    assert!(
        plan_said.contains(&format!("    pod/{STREET}-5f6-dead\n")),
        "{plan_said}"
    );
    let said = said.join("\n");
    assert!(
        said.contains(&format!(
            "not waited for: pod/{STREET}-5f6-dead, left over from a restart"
        )),
        "{said}"
    );
    assert!(!said.contains("still runs"), "{said}");
    assert_eq!(report.removed, dead);
    assert!(stand.asked().contains(&format!(
        "kubectl delete pod -n meridian --ignore-not-found {STREET}-5f6-dead {PLUGIN}-7a1-dead"
    )));
    let text = report_text(&asked(), &report);
    assert!(
        text.contains(&format!(
            "Removed 2 pods left over from a restart: pod/{STREET}-5f6-dead, pod/{PLUGIN}-7a1-dead"
        )),
        "{text}"
    );
}

#[test]
fn a_pending_or_terminating_old_pod_is_still_waited_for() {
    let held = workloads(
        &items(vec![
            at_revision(deployment("street", "9c5d480", 1, 1), "3"),
            replica_set(STREET, "6c7", "2"),
            replica_set(STREET, "9d8", "3"),
        ])
        .to_string(),
    );
    let old = format!("{REPO}:845bd06");
    let mut terminating = made_by(
        pod("street-terminating", "street", &old, 0),
        &format!("{STREET}-6c7"),
        "Running",
    );
    terminating["metadata"]["deletionTimestamp"] = json!("2026-09-29T10:00:00Z");
    let running = pods(
        &items(vec![
            made_by(
                pod("street-new", "street", &format!("{REPO}:9c5d480"), 0),
                &format!("{STREET}-9d8"),
                "Running",
            ),
            terminating,
            made_by(
                pod("street-pending", "street", &old, 0),
                &format!("{STREET}-6c7"),
                "Pending",
            ),
            made_by(
                pod("street-dead", "street", &old, 0),
                &format!("{STREET}-6c7"),
                "Failed",
            ),
        ])
        .to_string(),
    );

    let now = progress(8, &[], &held, &running);

    assert_eq!(
        now.waiting,
        [
            format!("deployment/{STREET}: pod/street-terminating still runs {old}"),
            format!("deployment/{STREET}: pod/street-pending still runs {old}"),
        ]
    );
    assert_eq!(now.left_over, ["street-dead"]);
    assert_eq!(now.ready, (0, 1));
    assert_eq!(
        now.now.as_deref(),
        Some("street: pod/street-terminating still on meridian-runtime:845bd06, terminating")
    );
}

#[test]
fn without_its_replica_sets_no_pod_is_taken_for_left_over() {
    // Where the listing holds no ReplicaSet, which one is current is not
    // known, and a pod is waited for rather than removed on a guess.
    let held = workloads(&items(vec![deployment("street", "9c5d480", 1, 1)]).to_string());
    let running = pods(
        &items(vec![made_by(
            pod("street-dead", "street", &format!("{REPO}:845bd06"), 0),
            &format!("{STREET}-6c7"),
            "Failed",
        )])
        .to_string(),
    );

    assert!(left_by_a_restart(&held, &running).is_empty());
}

// ── What is watched ──────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn off_a_terminal_it_says_what_it_waits_for_at_its_interval() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(WORKLOADS, items(vec![deployment("street", "845bd06", 1, 1)]))
        .json(WORKLOADS, items(vec![deployment("street", "9c5d480", 0, 1)]))
        .json(
            PODS,
            items(vec![json!({
                "metadata": { "name": "street-new", "labels": { "app.kubernetes.io/instance": "meridian",
                                                                "meridian.dev/component": "street" } },
                "spec": { "containers": [ { "name": "street", "image": format!("{REPO}:9c5d480") } ] },
                "status": { "containerStatuses": [ { "name": "street", "restartCount": 0,
                    "state": { "waiting": { "reason": "ContainerCreating" } } } ] }
            })]),
        )
        .json(JOBS, items(vec![job("meridian-meridian-runtime-migrate-8", Some("Complete"))]))
        .answering(UPGRADE, Ok("upgraded"));
    let plan = planned(&stand).await;
    let mut said = Vec::new();
    let mut log = Log::new(Duration::from_secs(20), |line: &str| {
        said.push(line.to_string())
    });

    // Time is paused, and moves only as the wait sleeps: seventy seconds of
    // polls every two, in no time at all.
    let failed = apply(
        &stand,
        &asked(),
        &plan,
        &Pace {
            poll: Duration::from_secs(2),
            timeout: Duration::from_secs(70),
        },
        &mut log,
    )
    .await
    .expect_err("it never became ready");
    drop(log);

    assert!(failed.contains("still waiting for"), "{failed}");
    let waited: Vec<&String> = said
        .iter()
        .filter(|line| line.contains("still waiting"))
        .collect();
    let now =
        "0 of 1 components ready: street: 0 of 1 ready; pod/street-new: street ContainerCreating";
    assert_eq!(
        waited,
        [
            &format!("[20s] still waiting, {now}"),
            &format!("[40s] still waiting, {now}"),
            &format!("[1m 00s] still waiting, {now}"),
        ],
        "{said:#?}"
    );
    for step in [
        "[0s] apply: started",
        "[0s] apply: done in 0s",
        "[0s] migration: done in 0s",
        "[1m 10s] components: failed after 1m 10s",
    ] {
        assert!(said.iter().any(|line| line == step), "{step}: {said:#?}");
    }
}

#[test]
fn a_terminal_is_shown_each_step_the_components_ready_and_what_is_waited_on() {
    let seconds = Duration::from_secs;
    let board = Board {
        title: "Upgrading meridian in meridian".into(),
        elapsed: seconds(64),
        steps: vec![
            (Step::Checks, Mark::Done(seconds(3))),
            (Step::Confirmation, Mark::Done(seconds(12))),
            (Step::Apply, Mark::Done(seconds(8))),
            (Step::Migration, Mark::Running(seconds(41))),
            (Step::Components, Mark::Running(seconds(41))),
            (Step::Cleanup, Mark::Pending),
        ],
        ready: Some((4, 7)),
        now: Some("conductor: 0 of 1 ready, waiting for its migration".into()),
    };

    assert_eq!(
        render(&board, 2, false),
        [
            "Upgrading meridian in meridian  1m 04s",
            "  ✓ checks                     3s",
            "  ✓ plan and confirmation     12s",
            "  ✓ apply                      8s",
            "  ⠹ migration                 41s",
            "  ⠹ components                41s  ready 4 of 7  ███████████░░░░░░░░░",
            "  · cleanup",
            "  waiting on conductor: 0 of 1 ready, waiting for its migration",
        ]
    );
    // The spinner turns with the frame; a failed step is marked as one.
    let mut failed = board.clone();
    failed.steps[4].1 = Mark::Failed(seconds(600));
    failed.now = None;
    let lines = render(&failed, 3, false);
    assert_eq!(lines[4], "  ⠸ migration                 41s");
    assert!(
        lines[5].starts_with("  ✗ components            10m 00s  ready 4 of 7"),
        "{lines:?}"
    );
    assert_eq!(lines.len(), 7, "{lines:?}");
}

#[test]
fn colour_is_escape_codes_this_writes_and_no_color_turns_it_off() {
    let board = Board {
        title: "Upgrading meridian in meridian".into(),
        elapsed: Duration::from_secs(3),
        steps: vec![(Step::Checks, Mark::Done(Duration::from_secs(3)))],
        ready: None,
        now: None,
    };

    let coloured = render(&board, 0, true).join("\n");
    assert!(coloured.contains("\x1b[32m✓\x1b[0m"), "{coloured:?}");
    assert!(!render(&board, 0, false).join("\n").contains('\x1b'));

    assert!(watch::colour(None));
    assert!(watch::colour(Some("".into())));
    assert!(!watch::colour(Some("1".into())));
}

// ── Launched plugins after an upgrade ────────────────────────────────────

/// A launched plugin's pod, as the chart's plugin template labels it and the
/// conductor names its image, on a sidecar tag, made at a time.
fn launched_pod(name: &str, tag: &str, created: &str) -> serde_json::Value {
    json!({
        "metadata": { "name": name, "creationTimestamp": created,
                      "labels": { "app.kubernetes.io/instance": "meridian",
                                  "meridian.dev/component": "sidecar",
                                  "meridian.dev/instance": "snaptrade",
                                  "meridian.dev/launched": "true" } },
        "spec": { "containers": [
            { "name": "sidecar", "image": format!("{REPO}:{tag}") },
            { "name": "plugin", "image": "localhost:5000/plugins/snaptrade@sha256:5663243f580d" } ] },
        "status": { "phase": "Running", "containerStatuses": [] }
    })
}

/// When the new launcher became ready.
const LAUNCHER_READY: &str = "2026-09-30T05:53:40Z";

/// 0.1.180 to 0.1.182 with SnapTrade launched: `before` is its pod before
/// the upgrade, if it had one, and `after` its pod once every component is
/// on the new image.
fn upgrading_with_a_plugin(before: Option<serde_json::Value>, after: serde_json::Value) -> Stand {
    let at = |component, tag| deployment(component, tag, 1, 1);
    let mut launcher = pod("launcher-new", "launcher", &format!("{REPO}:9c5d480"), 0);
    launcher["status"]["conditions"] =
        json!([{ "type": "Ready", "status": "True", "lastTransitionTime": LAUNCHER_READY }]);
    let before = items(
        [
            pod("conductor-old", "conductor", &format!("{REPO}:845bd06"), 0),
            pod("launcher-old", "launcher", &format!("{REPO}:845bd06"), 0),
        ]
        .into_iter()
        .chain(before)
        .collect(),
    );
    healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(
            WORKLOADS,
            items(vec![at("conductor", "845bd06"), at("launcher", "845bd06")]),
        )
        .json(
            WORKLOADS,
            items(vec![at("conductor", "9c5d480"), at("launcher", "9c5d480")]),
        )
        .json(PODS, before.clone())
        .json(PODS, before)
        .json(
            PODS,
            items(vec![
                pod("conductor-new", "conductor", &format!("{REPO}:9c5d480"), 0),
                launcher,
                after,
            ]),
        )
        .json(
            JOBS,
            items(vec![job(
                "meridian-meridian-runtime-migrate-8",
                Some("Complete"),
            )]),
        )
        .answering(UPGRADE, Ok("upgraded"))
}

async fn upgraded(stand: &Stand) -> Report {
    let plan = planned(stand).await;
    let mut said = Vec::new();
    apply(stand, &asked(), &plan, &pace(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    .unwrap_or_else(|failed| panic!("{failed}\n{said:?}"))
}

#[tokio::test]
async fn a_plugin_on_the_deployments_sidecar_is_not_said() {
    // Launched after the upgrade's new launcher was ready, on its sidecar.
    let stand = upgrading_with_a_plugin(
        None,
        launched_pod("snaptrade-b", "9c5d480", "2026-09-30T05:54:10Z"),
    );

    let report = upgraded(&stand).await;

    assert!(report.relaunch.is_empty(), "{:?}", report.relaunch);
    let text = report_text(&asked(), &report);
    assert!(!text.contains("Relaunch"), "{text}");
    assert!(!text.contains("meridian plugin"), "{text}");
    // Nothing is relaunched either way.
    assert!(!stand
        .asked()
        .iter()
        .any(|command| command.contains("plugin")));
}

#[tokio::test]
async fn a_plugin_left_on_the_old_sidecar_is_named_with_the_commands_that_move_it() {
    let launched = launched_pod("snaptrade-a", "845bd06", "2026-09-30T04:55:57Z");
    let stand = upgrading_with_a_plugin(Some(launched.clone()), launched);

    let report = upgraded(&stand).await;

    assert_eq!(report.relaunch.len(), 1, "{:?}", report.relaunch);
    assert_eq!(report.relaunch[0].instance, "snaptrade");
    assert!(!report.relaunch[0].during_rollout);
    let text = report_text(&asked(), &report);
    assert!(
        text.contains(
            "Relaunch this plugin to move it to this version's sidecar. Nothing was relaunched"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "  snaptrade  sidecar meridian-runtime:845bd06, and the deployment runs \
             meridian-runtime:9c5d480\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("keeps the sidecar it was launched with until it is relaunched"),
        "{text}"
    );
    assert!(
        text.contains(
            "  meridian plugin stop snaptrade\n  \
             meridian plugin launch snaptrade <version> --instance snaptrade\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("`meridian plugin list` names the version"),
        "{text}"
    );
    assert!(!text.contains("launched during the upgrade"), "{text}");
    // Said, and never done.
    let asked_for = stand.asked();
    assert!(
        !asked_for.iter().any(|command| command.contains("plugin")
            || command.starts_with("kubectl delete")
            || command.starts_with("kubectl rollout")),
        "{asked_for:#?}"
    );
}

#[tokio::test]
async fn a_plugin_launched_during_the_rollout_is_said_to_be() {
    // Stopped and launched again mid-upgrade, before the new launcher was
    // ready, as on 2026-09-30: the old launcher made it, on the old sidecar.
    let stand = upgrading_with_a_plugin(
        Some(launched_pod(
            "snaptrade-a",
            "845bd06",
            "2026-09-30T04:55:57Z",
        )),
        launched_pod("snaptrade-b", "845bd06", "2026-09-30T05:53:31Z"),
    );

    let report = upgraded(&stand).await;

    assert_eq!(report.relaunch.len(), 1, "{:?}", report.relaunch);
    assert!(report.relaunch[0].during_rollout);
    let text = report_text(&asked(), &report);
    assert!(
        text.contains(
            "launched during the upgrade: pod/snaptrade-b started before the new launcher was ready"
        ),
        "{text}"
    );
    assert!(
        text.contains("can be launched by the old launcher"),
        "{text}"
    );
    assert!(
        text.contains("meridian plugin launch snaptrade <version> --instance snaptrade"),
        "{text}"
    );
}

#[test]
fn a_live_plugin_is_moved_by_plugin_dev_and_an_unnamed_one_by_placeholders() {
    let mut live = launched_pod("snaptrade-a", "845bd06", "2026-09-30T04:55:57Z");
    live["metadata"]["labels"]["meridian.dev/live"] = json!("true");
    let mut unnamed = launched_pod("other-a", "845bd06", "2026-09-30T04:55:57Z");
    unnamed["metadata"]["labels"]["meridian.dev/instance"] = json!("other");
    unnamed["spec"]["containers"][1]["image"] = json!("ghcr.io/example/other:0.1.0");
    let held = pods(
        &items(vec![
            pod("launcher-new", "launcher", &format!("{REPO}:9c5d480"), 0),
            live,
            unnamed,
        ])
        .to_string(),
    );

    let relaunch = to_relaunch(&held, None);

    assert_eq!(relaunch.len(), 2, "{relaunch:?}");
    assert_eq!(
        relaunch[0].commands()[1],
        "meridian plugin dev --instance snaptrade"
    );
    assert_eq!(
        relaunch[1].commands()[1],
        "meridian plugin launch <name> <version> --instance other"
    );
    let text = relaunch_text(&relaunch);
    assert!(text.contains("these 2 plugins"), "{text}");
    assert!(
        text.contains("  meridian plugin dev --instance snaptrade   (in the plugin's directory)\n"),
        "{text}"
    );
    assert!(text.contains("names the plugin and version"), "{text}");
}

// ── HTTPS for a local deployment ─────────────────────────────────────────

const SECRET: &str =
    "kubectl get secret meridian-tls -n meridian --ignore-not-found -o jsonpath={.data.tls\\.crt}";
const WRITE_SECRET: &str =
    "kubectl apply --server-side --force-conflicts --field-manager meridian -f - <<Secret";
const SETS: &str =
    " --set ingress.tls.secretName=meridian-tls --set dashboard.url=https://meridian.localhost";

fn https(authority: &std::sync::Arc<crate::authority::Authority>) -> Asked {
    Asked {
        https: true,
        authority: Some(authority.clone()),
        ..asked()
    }
}

fn this_machines() -> std::sync::Arc<crate::authority::Authority> {
    std::sync::Arc::new(crate::authority::Authority::make("m", 0).unwrap())
}

#[tokio::test]
async fn https_writes_the_certificate_first_then_one_upgrade_moves_the_address() {
    let authority = this_machines();
    let asked = https(&authority);
    let stand = upgrading()
        .answering(SECRET, Ok(""))
        .answering(&format!("{UPGRADE}{SETS}"), Ok("upgraded"));
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("refused: {said:?}");
    };
    assert_eq!(plan.https.as_deref(), Some("meridian.localhost"));
    assert!(
        !stand.asked().contains(&WRITE_SECRET.to_string()),
        "nothing written by a check"
    );
    let text = plan_text(&asked, &plan);
    assert!(
        text.contains(
            "write a certificate for meridian.localhost and *.plugins.meridian.localhost"
        ),
        "{text}"
    );
    assert!(
        text.contains("becomes https://meridian.localhost"),
        "{text}"
    );
    assert!(text.contains(SETS.trim()), "{text}");

    let report = apply(&stand, &asked, &plan, &pace(), &mut |_: &str| {})
        .await
        .unwrap();
    let commands = stand.asked();
    let written = commands
        .iter()
        .position(|c| c == WRITE_SECRET)
        .expect("written");
    let upgraded = commands
        .iter()
        .position(|c| c == &format!("{UPGRADE}{SETS}"))
        .expect("upgraded with the address");
    assert!(written < upgraded, "{commands:#?}");
    assert!(report_text(&asked, &report).contains("Issued a certificate for meridian.localhost"));
}

#[tokio::test]
async fn https_at_the_version_it_is_at_already_is_still_one_upgrade() {
    let authority = this_machines();
    let stand = healthy()
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .answering(SECRET, Ok(""));
    let mut said = Vec::new();
    let checked = check(&stand, &https(&authority), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;
    let Checked::Upgrade(plan) = checked else {
        panic!("not an upgrade: {said:?}");
    };
    assert_eq!(plan.to.version, "0.1.182");
    assert!(said.join("\n").contains("moves its address to https"));
}

#[tokio::test]
async fn https_for_a_firms_own_name_is_refused_and_nothing_is_changed() {
    let authority = this_machines();
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .instead(
            OWN_VALUES,
            Ok(r#"{"ingress":{"enabled":true,"host":"meridian.firm.example"}}"#),
        );
    let mut said = Vec::new();
    let checked = check(&stand, &https(&authority), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;
    assert!(matches!(checked, Checked::Refused));
    assert!(said.join("\n").contains("meridian.firm.example"));
    assert!(!stand.changed_anything());
    assert!(!stand.asked().iter().any(|c| c.contains("<<")));
}

#[tokio::test]
async fn a_certificate_this_machine_wrote_is_renewed_when_due_without_being_asked() {
    let authority = this_machines();
    let elsewhere = crate::authority::Authority::make("m", 0).unwrap();
    let theirs = elsewhere.issue("meridian.localhost", 0).unwrap();
    let encoded = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&theirs.cert_pem)
    };
    let stand = healthy()
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .instead(
            OWN_VALUES,
            Ok(r#"{"ingress":{"enabled":true,"host":"meridian.localhost","tls":{"secretName":"meridian-tls"}}}"#),
        )
        .answering(SECRET, Ok(&encoded));
    let asked = Asked {
        authority: Some(authority),
        ..asked()
    };
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("not renewed: {said:?}");
    };
    let step = plan.certificate.as_ref().expect("a certificate step");
    assert!(step
        .new
        .as_ref()
        .is_some_and(|(_, why)| why.contains("another authority")));
    // Renewing sets no values: the address is where it was.
    assert!(plan.https.is_none());
    assert!(!helm_arguments(&asked, &plan).iter().any(|a| a == "--set"));
}

#[test]
fn where_it_is_reached_is_read_and_nothing_else() {
    let reached = reached_in(
        r#"{"deployment":{"enrolmentCode":"ENROL-DO-NOT-PRINT"},
            "ingress":{"enabled":true,"host":"meridian.localhost","tls":{"secretName":"meridian-tls"}}}"#,
    )
    .unwrap();
    assert_eq!(reached.host, "meridian.localhost");
    assert_eq!(reached.secret.as_deref(), Some("meridian-tls"));
    assert!(!format!("{reached:?}").contains("ENROL"));
    assert_eq!(
        reached_in(r#"{"ingress":{"enabled":false,"host":"x.localhost"}}"#),
        None
    );
}

// ── --set (step 3b) ──────────────────────────────────────────────────────

fn with_sets(sets: &[&str]) -> Asked {
    Asked {
        sets: sets.iter().map(|set| set.to_string()).collect(),
        ..asked()
    }
}

#[test]
fn a_set_is_read_as_helm_reads_it() {
    assert_eq!(
        set_values("resilience.profile=ha").unwrap(),
        json!({ "resilience": { "profile": "ha" } })
    );
    assert_eq!(
        set_values("a.on=true,a.n=3,a.zero=0,a.lead=007,a.gone=null,a.text=x\\,y").unwrap(),
        json!({ "a": { "on": true, "n": 3, "zero": 0, "lead": "007", "gone": null, "text": "x,y" } })
    );
    assert_eq!(
        set_values("zones={a,b},nodeSelector.kubernetes\\.io/os=linux,list[1].name=x").unwrap(),
        json!({ "zones": ["a", "b"], "nodeSelector": { "kubernetes.io/os": "linux" },
                "list": [null, { "name": "x" }] })
    );
    assert!(set_values("resilience.profile")
        .unwrap_err()
        .contains("not key=value"));
    assert!(set_values("a..b=1").unwrap_err().contains("names no key"));
    assert_eq!(set_keys("a.b=1,c=d\\,e"), ["a.b", "c"]);
    for secret in [
        "deployment.enrolmentCode",
        "dashboard.oidc.clientSecret",
        "backup.walArchive.cipherSecret",
        "key.existingSecret",
        "database.password",
        "registry.token",
    ] {
        assert!(secret_key(secret), "{secret}");
    }
    for plain in [
        "resilience.profile",
        "tls.internal.enabled",
        "backup.walArchive.enabled",
    ] {
        assert!(!secret_key(plain), "{plain}");
    }
    assert_eq!(
        shown_set("resilience.profile=ha,deployment.enrolmentCode=ENROL-X"),
        "resilience.profile=ha,deployment.enrolmentCode=<withheld>"
    );
}

#[tokio::test]
async fn a_set_is_an_upgrade_at_the_version_it_is_at_shown_by_path_and_given_to_helm() {
    let stand = healthy()
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(WORKLOADS, items(vec![]));
    let asked = with_sets(&["tls.internal.enabled=true"]);
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("not an upgrade: {said:?}");
    };
    assert_eq!(plan.changes, [Change::Set("tls".into())]);
    let said = said.join("\n");
    assert!(
        said.contains("--set tls.internal.enabled read: 1 change to the deployment's own values"),
        "{said}"
    );
    assert!(said.contains("changes its values"), "{said}");
    let text = plan_text(&asked, &plan);
    assert!(
        text.contains(
            "Its values, with --set tls.internal.enabled merged over them (values not shown):\n    tls: set"
        ),
        "{text}"
    );
    assert!(
        text.contains("--reset-then-reuse-values --timeout 10m --set tls.internal.enabled=true"),
        "{text}"
    );
    assert!(plan.patroni_move.is_none());
    assert!(!stand.changed_anything());

    // A --set saying what the values say already is nothing to do.
    let checked = check(
        &stand,
        &with_sets(&["deployment.id=DEP-X"]),
        &mut |_: &str| {},
    )
    .await;
    let Checked::Current(said) = checked else {
        panic!("not current");
    };
    assert!(
        said.contains("--set deployment.id change nothing in its values"),
        "{said}"
    );
}

#[tokio::test]
async fn a_set_value_whose_key_names_a_secret_is_never_echoed_and_helm_is_given_it() {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(WORKLOADS, items(vec![]));
    let asked = with_sets(&[
        "deployment.enrolmentCode=ENROL-SET-DO-NOT-PRINT",
        "dashboard.oidc.clientSecret=OIDC-DO-NOT-PRINT,resilience.profile=tolerant",
    ]);
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("refused: {said:?}");
    };
    let text = plan_text(&asked, &plan);
    let everything = format!("{}\n{text}", said.join("\n"));
    for secret in [
        "ENROL-SET-DO-NOT-PRINT",
        "OIDC-DO-NOT-PRINT",
        "ENROL-DO-NOT-PRINT",
    ] {
        assert!(!everything.contains(secret), "{secret}: {everything}");
    }
    assert!(
        text.contains("--set deployment.enrolmentCode=<withheld>"),
        "{text}"
    );
    assert!(
        text.contains("--set dashboard.oidc.clientSecret=<withheld>,resilience.profile=tolerant"),
        "{text}"
    );
    assert!(text.contains("deployment.enrolmentCode: changed"), "{text}");
    let given = helm_arguments(&asked, &plan);
    assert!(given.contains(&"deployment.enrolmentCode=ENROL-SET-DO-NOT-PRINT".to_string()));
}

// ── The move under Patroni, in two upgrades (ruling 4) ────────────────────

fn database_set_of_shape(replicas: u64, patroni: bool) -> serde_json::Value {
    let mut set = database();
    set["spec"]["replicas"] = json!(replicas);
    set["status"]["replicas"] = json!(replicas);
    set["status"]["updatedReplicas"] = json!(replicas);
    set["status"]["readyReplicas"] = json!(replicas);
    if patroni {
        set["spec"]["template"]["metadata"] =
            json!({ "labels": { "meridian.dev/database-manager": "patroni" } });
    }
    set
}

const TO_HA: &str = "helm upgrade meridian oci://ghcr.io/open-meridian/charts/meridian-runtime --version 0.1.182 --namespace meridian --reset-then-reuse-values --timeout 10m --set resilience.profile=ha";

/// 0.1.180 to 0.1.182 with ha, the database running alone: two upgrades.
fn moving_to_ha() -> Stand {
    let new = |component| deployment(component, "9c5d480", 1, 1);
    healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .json(LIST, listed(9, "deployed", "0.1.182", "9c5d480"))
        .json(
            WORKLOADS,
            items(vec![
                deployment("conductor", "845bd06", 1, 1),
                database_set_of_shape(1, false),
            ]),
        )
        .json(
            WORKLOADS,
            items(vec![new("conductor"), database_set_of_shape(1, true)]),
        )
        .json(PODS, items(vec![]))
        .json(JOBS, items(vec![]))
        // No JetStream set before, and none of its claims left (item 191).
        .json(SETS_AND_CLAIMS, items(vec![]))
        .answering(TO_HA, Ok("Release \"meridian\" has been upgraded."))
}

#[tokio::test]
async fn a_database_moving_under_patroni_is_said_before_asking_and_both_upgrades_run() {
    let stand = moving_to_ha();
    let asked = with_sets(&["resilience.profile=ha"]);
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &asked, &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("refused: {said:?}");
    };
    assert_eq!(
        plan.patroni_move,
        Some(PatroniMove {
            standbys: 2,
            finishing: false
        })
    );
    let text = plan_text(&asked, &plan);
    assert!(
        text.contains("Its database moves under Patroni, which takes two upgrades, and this one approval covers both."),
        "{text}"
    );
    assert!(
        text.contains("adds its 2 standbys, which clone from it"),
        "{text}"
    );

    let mut said = Vec::new();
    let report = apply(&stand, &asked, &plan, &pace(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    .unwrap_or_else(|failed| panic!("{failed}\n{said:#?}"));
    let upgrades = stand.asked().iter().filter(|c| c.as_str() == TO_HA).count();
    assert_eq!(upgrades, 2, "{:#?}", stand.asked());
    assert_eq!(report.revision, 9);
    let said = said.join("\n");
    assert!(
        said.contains(
            "The first of two upgrades: the database moves under Patroni, member 0 alone."
        ),
        "{said}"
    );
    assert!(said.contains("Applied (1 of 2) as revision 8"), "{said}");
    assert!(
        said.contains("Member 0 is ready under Patroni (revision 8). The second upgrade"),
        "{said}"
    );
    assert!(said.contains("Applied (2 of 2) as revision 9"), "{said}");
}

#[tokio::test]
async fn a_first_upgrade_that_stops_says_which_step_and_runs_no_second() {
    let stand = moving_to_ha().instead(TO_HA, Err("Error: UPGRADE FAILED: timed out"));
    let asked = with_sets(&["resilience.profile=ha"]);
    let plan = match check(&stand, &asked, &mut |_: &str| {}).await {
        Checked::Upgrade(plan) => *plan,
        _ => panic!("refused"),
    };
    let refusal = apply(&stand, &asked, &plan, &pace(), &mut |_: &str| {})
        .await
        .unwrap_err();
    assert!(
        refusal.starts_with("the first of the two upgrades stopped: helm refused the upgrade"),
        "{refusal}"
    );
    assert!(
        refusal.contains("The second, which adds the database's 2 standbys, was not run."),
        "{refusal}"
    );
    assert!(
        refusal.contains("`meridian upgrade-deployment -n meridian` with the same values runs it"),
        "{refusal}"
    );
    assert_eq!(
        stand.asked().iter().filter(|c| c.as_str() == TO_HA).count(),
        1
    );
}

#[tokio::test]
async fn the_second_upgrade_alone_finishes_a_move_and_the_way_back_is_one_upgrade() {
    // Half moved: under Patroni at one member, ha in its own values, at the
    // version it is at. Nothing changes in the values, and it is still an
    // upgrade: the second.
    let stand = healthy()
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .instead(
            OWN_VALUES,
            Ok(
                &json!({ "deployment": { "enrolmentCode": "ENROL-DO-NOT-PRINT" },
                        "resilience": { "profile": "ha" } })
                .to_string(),
            ),
        )
        .json(WORKLOADS, items(vec![database_set_of_shape(1, true)]));
    let mut said = Vec::new();
    let Checked::Upgrade(plan) = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    else {
        panic!("not an upgrade: {said:?}");
    };
    assert_eq!(
        plan.patroni_move,
        Some(PatroniMove {
            standbys: 2,
            finishing: true
        })
    );
    assert!(said
        .join("\n")
        .contains("adds the standbys its database's move under Patroni left to add"));
    assert!(
        plan_text(&asked(), &plan).contains("this upgrade is the second, adding its 2 standbys")
    );

    // Back to tolerant from ha: Patroni keeps it, one upgrade.
    let stand = healthy()
        .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
        .instead(
            OWN_VALUES,
            Ok(&json!({ "resilience": { "profile": "ha" } }).to_string()),
        )
        .json(WORKLOADS, items(vec![database_set_of_shape(3, true)]));
    let asked = with_sets(&["resilience.profile=tolerant"]);
    let Checked::Upgrade(plan) = check(&stand, &asked, &mut |_: &str| {}).await else {
        panic!("not an upgrade");
    };
    assert_eq!(plan.patroni_move, None);
    assert_eq!(plan.changes, [Change::Changed("resilience.profile".into())]);
}

#[test]
fn standbys_are_counted_as_the_chart_counts_them() {
    assert_eq!(standbys_in(&json!({})), 0);
    assert_eq!(
        standbys_in(&json!({ "resilience": { "profile": "ha" } })),
        2
    );
    assert_eq!(
        standbys_in(&json!({ "resilience": { "profile": "ha" },
                             "database": { "brought": { "standbys": 0 } } })),
        0
    );
    assert_eq!(
        standbys_in(&json!({ "resilience": { "profile": "ha" },
                             "database": { "brought": { "enabled": false } } })),
        0
    );
    assert_eq!(
        standbys_in(&json!({ "database": { "brought": { "standbys": 2 } } })),
        2
    );
}

// ── Page checksums said among the checks (ruling 1058) ───────────────────

fn conductor_pod(marked: bool) -> serde_json::Value {
    let mut pod = pod("conductor-new", "conductor", &format!("{REPO}:9c5d480"), 0);
    pod["status"]["phase"] = json!("Running");
    if marked {
        pod["spec"]["containers"][0]["env"] =
            json!([{ "name": crate::probe::MARKER, "value": "7" }]);
    }
    pod
}

const PROBE: &str =
    "kubectl exec -n meridian conductor-new -c conductor -- timeout 30 meridian-conductor probe";

#[tokio::test]
async fn a_database_without_page_checksums_is_said_with_the_guided_step() {
    let probe = json!({ "component": "conductor", "paths": [
        { "path": "database", "address": "db:5432", "ok": true,
          "data_checksums": "off", "full_page_writes": "on" } ] });
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(WORKLOADS, items(vec![database()]))
        .json(PODS, items(vec![conductor_pod(true)]))
        // It exits 1 when a path does not answer, and prints its answer.
        .answering(
            PROBE,
            Err(&format!(
                "{probe}\nERROR conductor: a path it needs did not answer"
            )),
        );
    let mut said = Vec::new();
    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;
    assert!(matches!(checked, Checked::Upgrade(_)));
    let said = said.join("\n");
    assert!(
        said.contains("worth    the database this deployment brought has no page checksums"),
        "{said}"
    );
    assert!(
        said.contains("`meridian upgrade-deployment --enable-checksums -n meridian`"),
        "{said}"
    );

    // A runtime older than the probe is never asked it: it would take
    // `probe` for nothing and start a second conductor.
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(WORKLOADS, items(vec![database()]))
        .json(PODS, items(vec![conductor_pod(false)]));
    let _ = check(&stand, &asked(), &mut |_: &str| {}).await;
    assert!(
        !stand.asked().iter().any(|c| c.contains("probe")),
        "{:#?}",
        stand.asked()
    );
}

const METADATA: &str = "helm get metadata meridian --namespace meridian -o json";

#[tokio::test]
async fn with_helm_4_the_charts_counts_are_forced_only_where_the_release_was_applied_server_side() {
    let helm_4 = || {
        healthy()
            .instead("helm version --short", Ok("v4.2.3+g43e8b7f"))
            .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
            .json(WORKLOADS, items(vec![]))
    };
    // Applied server-side last: a field another manager set is a conflict
    // there, and the chart's counts are forced over it.
    let stand = helm_4().json(
        METADATA,
        serde_json::json!({"name": "meridian", "revision": 7, "applyMethod": "ssa"}),
    );
    let plan = planned(&stand).await;
    assert!(plan.force_conflicts);
    assert!(helm_arguments(&asked(), &plan).contains(&"--force-conflicts".to_string()));
    // Merged client-side last, said or not (a release Helm 3 installed says
    // nothing): Helm 4 merges it client-side again, where the flag is an
    // error after the hooks have run.
    for metadata in [
        serde_json::json!({"name": "meridian", "revision": 7, "applyMethod": "csa"}),
        serde_json::json!({"name": "meridian", "revision": 7}),
    ] {
        let plan = planned(&helm_4().json(METADATA, metadata)).await;
        assert!(!plan.force_conflicts);
        assert!(!helm_arguments(&asked(), &plan).contains(&"--force-conflicts".to_string()));
    }
    // Not read: refused, with nothing changed, rather than guessed.
    let unread = helm_4().answering(METADATA, Err("Error: forbidden"));
    let mut said = Vec::new();
    let checked = check(&unread, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;
    assert!(matches!(checked, Checked::Refused), "{said:?}");
    assert!(
        said.join("\n")
            .contains("how Helm last applied meridian could not be read: Error: forbidden"),
        "{said:?}"
    );
    assert!(!unread.changed_anything());
    // Helm 3 merges on the client, has no such flag, and is not asked.
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(WORKLOADS, items(vec![]));
    let plan = planned(&stand).await;
    assert!(!plan.force_conflicts);
    assert!(!helm_arguments(&asked(), &plan).contains(&"--force-conflicts".to_string()));
    assert!(!stand.asked().iter().any(|c| c == METADATA));
}

#[tokio::test]
async fn metadata_helm_4_gives_that_cannot_be_read_as_its_json_refuses_the_upgrade() {
    for answer in [
        "",
        "WARNING: Kubernetes configuration file is group-readable",
        "[]",
        r#"{"name": "meridian", "applyMethod": 4}"#,
    ] {
        let stand = healthy()
            .instead("helm version --short", Ok("v4.2.3+g43e8b7f"))
            .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
            .json(WORKLOADS, items(vec![]))
            .answering(METADATA, Ok(answer));
        let mut said = Vec::new();
        let checked = check(&stand, &asked(), &mut |line: &str| {
            said.push(line.to_string())
        })
        .await;
        assert!(matches!(checked, Checked::Refused), "{answer:?}: {said:?}");
        assert!(
            said.join("\n").contains(
                "how Helm last applied meridian could not be read: `helm get metadata` did not \
                 answer in its JSON"
            ),
            "{said:?}"
        );
        assert!(!stand.changed_anything());
    }
}

/// A plugin the launcher launched, as its Deployment is listed among the
/// release's workloads.
fn launched(instance: &str) -> serde_json::Value {
    json!({
        "kind": "Deployment",
        "metadata": {
            "name": format!("om-plugin-{instance}"),
            "labels": {
                "app.kubernetes.io/instance": "meridian",
                "meridian.dev/launched": "true",
                "meridian.dev/instance": instance,
            },
        },
        "spec": { "replicas": 1, "template": { "spec": { "containers": [] } } },
        "status": {},
    })
}

const SECRETS: &str = "kubectl get secrets -n meridian -l app.kubernetes.io/instance=meridian -o jsonpath={range .items[*]}{.metadata.name}{\"\\t\"}{.metadata.managedFields}{\"\\n\"}{end} --show-managed-fields";

/// A Secret as the cluster lists it for the check: its name, a tab, and its
/// managed fields, one entry per `managers`. "helm apply" is Helm's
/// server-side apply, which owns the annotation that names the release;
/// "other apply" another manager's; anything else a client-side write.
fn secret_listed(name: &str, managers: &[&str]) -> String {
    let managed = |manager: &&str| match *manager {
        "helm apply" => json!({
            "manager": "helm",
            "operation": "Apply",
            "fieldsV1": {
                "f:metadata": { "f:annotations": { "f:meta.helm.sh/release-name": {} } },
                "f:data": { "f:tiingo.password": {} },
            },
        }),
        "other apply" => json!({
            "manager": "kubectl",
            "operation": "Apply",
            "fieldsV1": { "f:metadata": { "f:labels": { "f:note": {} } } },
        }),
        manager => json!({
            "manager": manager,
            "operation": "Update",
            "fieldsV1": {
                "f:metadata": { "f:annotations": { "f:meta.helm.sh/release-name": {} } },
                "f:data": { "f:tiingo.password": {} },
            },
        }),
    };
    let managed: Vec<serde_json::Value> = managers.iter().map(managed).collect();
    format!("{name}\t{}\n", json!(managed))
}

/// The Secret the broker keeps the launched plugins' credentials in.
fn launched_secret(managers: &[&str]) -> String {
    secret_listed("meridian-meridian-runtime-broker-launched", managers)
}

/// A Secret of the release's that is not the launched plugins'.
fn another_secret(managers: &[&str]) -> String {
    secret_listed("meridian-meridian-runtime-key", managers)
}

/// A stand whose Helm merges this upgrade on the client: Helm 3, which only
/// ever does, and Helm 4 over a newest revision merged so (a revision Helm 3
/// made says nothing of how).
fn merging_on_the_client(helm: u32, workloads: Vec<serde_json::Value>) -> Stand {
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(WORKLOADS, items(workloads));
    if helm < 4 {
        return stand;
    }
    stand
        .instead("helm version --short", Ok("v4.2.3+g43e8b7f"))
        .json(METADATA, json!({"name": "meridian", "revision": 7}))
}

#[tokio::test]
async fn a_client_side_merge_over_a_launched_secret_once_applied_on_the_server_is_refused_while_plugins_are_launched(
) {
    let refused = |stand: Stand| async move {
        let mut said = Vec::new();
        let checked = check(&stand, &asked(), &mut |line: &str| {
            said.push(line.to_string())
        })
        .await;
        assert!(matches!(checked, Checked::Refused), "{said:?}");
        assert!(!stand.changed_anything());
        // The Secret says it: no earlier revision is asked of Helm, which
        // may keep none that was applied on the server.
        assert!(!stand.asked().iter().any(|c| c.contains("--revision")));
        said.join("\n")
    };
    for helm in [3, 4] {
        // Applied on the server once, written by the broker since, and two
        // plugins are launched.
        let stand = merging_on_the_client(helm, vec![launched("tiingo"), launched("alpaca")])
            .instead(
                SECRETS,
                Ok(&[
                    another_secret(&["helm"]),
                    launched_secret(&["helm apply", "unknown"]),
                ]
                .concat()),
            );
        let said = refused(stand).await;
        assert!(
            said.contains(
                "Helm would merge this upgrade on the client, and the Secret that keeps \
                 meridian's launched plugins' credentials was applied on the server before, \
                 while 2 launched plugins hold a credential: alpaca, tiingo"
            ),
            "helm {helm}: {said}"
        );
        assert!(
            said.contains(
                "Stop them, upgrade, and launch them again (a stopped plugin has no credential \
                 to lose):\n  meridian plugin stop alpaca\n  meridian plugin stop tiingo"
            ),
            "helm {helm}: {said}"
        );

        // Nothing launched: no credential to lose, and no Secret asked for.
        let none = merging_on_the_client(helm, vec![]);
        planned(&none).await;
        assert!(!none.asked().iter().any(|c| c.contains("secret")));

        // Launched, and the Secret was only ever merged on the client; or
        // an apply that is not Helm's wrote it; or another Secret of the
        // release's was applied on the server, not it; or it has no managed
        // fields; or there is none.
        for secrets in [
            launched_secret(&["helm", "unknown"]),
            launched_secret(&["helm", "other apply"]),
            [another_secret(&["helm apply"]), launched_secret(&["helm"])].concat(),
            "meridian-meridian-runtime-broker-launched\t\n".to_string(),
            String::new(),
        ] {
            let merged = merging_on_the_client(helm, vec![launched("tiingo")])
                .instead(SECRETS, Ok(&secrets));
            let plan = planned(&merged).await;
            assert!(!plan.force_conflicts);
            assert!(merged.asked().iter().any(|c| c == SECRETS));
        }

        // The Secrets not listed, or not as they were asked for: refused
        // rather than taken for never applied on the server.
        for answer in [
            Err("Error: forbidden"),
            Ok("meridian-meridian-runtime-broker-launched"),
            Ok("meridian-meridian-runtime-broker-launched\tmap[manager:helm]"),
            Ok("meridian-meridian-runtime-broker-launched\t{\"operation\": \"Apply\"}"),
            Ok("meridian-meridian-runtime-broker-launched\t[{\"operation\": 4}]"),
        ] {
            let unread =
                merging_on_the_client(helm, vec![launched("tiingo")]).instead(SECRETS, answer);
            let said = refused(unread).await;
            assert!(
                said.contains(
                    "whether the Secret that keeps meridian's launched plugins' credentials was \
                     ever applied on the server could not be read"
                ),
                "helm {helm}: {said}"
            );
        }

        // The workloads not listed: who is launched is not known, so a
        // Secret once applied on the server refuses.
        let unlisted = merging_on_the_client(helm, vec![])
            .instead(WORKLOADS, Err("Error: forbidden"))
            .instead(SECRETS, Ok(&launched_secret(&["helm apply"])));
        let said = refused(unlisted).await;
        assert!(
            said.contains(
                "was applied on the server before, and which plugins are launched could not be \
                 listed"
            ),
            "helm {helm}: {said}"
        );
    }

    // Helm 4 over a newest revision applied on the server applies there
    // again: nothing is merged on the client, and no Secret is asked for.
    let server = merging_on_the_client(4, vec![launched("tiingo")])
        .instead(METADATA, Ok(r#"{"revision": 7, "applyMethod": "ssa"}"#));
    assert!(planned(&server).await.force_conflicts);
    assert!(!server.asked().iter().any(|c| c.contains("secret")));
}

#[tokio::test]
async fn a_helm_whose_version_cannot_be_read_is_asked_how_it_applies_and_skips_no_check() {
    // Not the `--short` shape: no version is read from it. It is not known
    // to be Helm 3, so it is asked how it last applied the release, and a
    // merge on the client is checked against the Secret as any other.
    let unversioned = |metadata: serde_json::Value| {
        healthy()
            .instead(
                "helm version --short",
                Ok(r#"version.BuildInfo{Version:"v4.3.2"}"#),
            )
            .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
            .json(WORKLOADS, items(vec![launched("tiingo")]))
            .json(METADATA, metadata)
            .instead(SECRETS, Ok(&launched_secret(&["helm apply", "unknown"])))
    };
    let stand = unversioned(json!({"revision": 7, "applyMethod": "csa"}));
    let mut said = Vec::new();
    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;
    let said = said.join("\n");
    assert!(matches!(checked, Checked::Refused), "{said}");
    assert!(
        said.contains("while 1 launched plugin holds a credential: tiingo"),
        "{said}"
    );
    assert!(!stand.changed_anything());

    // Applied on the server last: the chart's counts are forced, as for a
    // Helm known to be 4.
    let server = unversioned(json!({"revision": 7, "applyMethod": "ssa"}));
    assert!(planned(&server).await.force_conflicts);
}

#[tokio::test]
async fn what_changed_after_the_checks_is_refused_before_anything_changes() {
    for helm in [3, 4] {
        // Nothing launched at the checks; tiingo launched while the plan
        // waited for its approval, over a Secret Helm once applied on the
        // server.
        let stand = merging_on_the_client(helm, vec![])
            .json(WORKLOADS, items(vec![launched("tiingo")]))
            .instead(SECRETS, Ok(&launched_secret(&["helm apply", "unknown"])))
            .answering(UPGRADE, Ok("upgraded"));
        let plan = planned(&stand).await;
        let refused = apply(&stand, &asked(), &plan, &pace(), &mut |_: &str| {})
            .await
            .expect_err("a plugin launched since the checks");
        assert!(
            refused.contains("nothing was changed")
                && refused.contains("while 1 launched plugin holds a credential: tiingo"),
            "helm {helm}: {refused}"
        );
        assert!(!stand.changed_anything(), "{:?}", stand.asked());
        assert!(!stand.asked().iter().any(|c| c.starts_with("kubectl apply")));
    }

    // Helm 4: merged on the client at the checks, applied on the server by
    // another upgrade since. The plan was made without `--force-conflicts`.
    let stand = merging_on_the_client(4, vec![])
        .json(METADATA, json!({"revision": 8, "applyMethod": "ssa"}))
        .answering(UPGRADE, Ok("upgraded"));
    let plan = planned(&stand).await;
    assert!(!plan.force_conflicts);
    let refused = apply(&stand, &asked(), &plan, &pace(), &mut |_: &str| {})
        .await
        .expect_err("applied another way since the checks");
    assert!(
        refused.contains("how Helm last applied meridian changed after the checks")
            && refused.contains("Nothing was changed"),
        "{refused}"
    );
    assert!(!stand.changed_anything(), "{:?}", stand.asked());

    // And not read again: refused, saying so.
    let stand = merging_on_the_client(4, vec![])
        .answering(METADATA, Err("Error: forbidden"))
        .answering(UPGRADE, Ok("upgraded"));
    let plan = planned(&stand).await;
    let refused = apply(&stand, &asked(), &plan, &pace(), &mut |_: &str| {})
        .await
        .expect_err("not read again");
    assert!(
        refused.contains("how Helm last applied meridian could not be read: Error: forbidden")
            && refused.contains("nothing was changed"),
        "{refused}"
    );
    assert!(!stand.changed_anything(), "{:?}", stand.asked());
}

#[tokio::test]
async fn no_value_the_upgrades_checks_read_reaches_what_is_said() {
    // The check asks for each Secret's name and managed fields, never what
    // it holds. Whatever comes back, a value in it is not said: in a
    // refusal, a failure to read, a plan or a command. Nor is a value of
    // Helm's own answers.
    const PLANTED: &str = "UExBTlRFRC1TRUNSRVQtVkFMVUU=";
    let merging = |helm: u32| {
        merging_on_the_client(helm, vec![launched("tiingo")]).instead(
            OWN_VALUES,
            Ok(
                &json!({ "deployment": { "id": "DEP-X", "enrolmentCode": PLANTED },
                        "ingress": { "enabled": true, "host": "meridian.localhost" } })
                .to_string(),
            ),
        )
    };
    let named = "meridian-meridian-runtime-broker-launched";
    let mut stands = Vec::new();
    for helm in [3, 4] {
        // Refused: once applied on the server, a value among its fields.
        let applied = launched_secret(&["helm apply", "unknown"]).replace("unknown", PLANTED);
        stands.push((true, merging(helm).instead(SECRETS, Ok(&applied))));
        // Refused: a Secret listed whole and cut short, the value in it.
        let whole = format!("{{\"items\": [{{\"data\": {{\"tiingo.password\": \"{PLANTED}\"");
        stands.push((true, merging(helm).instead(SECRETS, Ok(&whole))));
        // Refused: managed fields that are not a list, the value in them.
        let not_a_list = format!("{named}\t{{\"data\": {{\"tiingo.password\": \"{PLANTED}\"}}}}");
        stands.push((true, merging(helm).instead(SECRETS, Ok(&not_a_list))));
        // Planned.
        let merged = launched_secret(&["helm", "unknown"]).replace("unknown", PLANTED);
        stands.push((false, merging(helm).instead(SECRETS, Ok(&merged))));
    }
    // Refused: Helm 4's metadata that is not JSON, the value in it.
    stands.push((
        true,
        merging(4).instead(METADATA, Ok(&format!("{{\"labels\": \"{PLANTED}"))),
    ));
    // Planned: Helm 4 applying on the server, the value in its metadata.
    stands.push((
        false,
        merging(4).instead(
            METADATA,
            Ok(
                &json!({"revision": 7, "applyMethod": "ssa", "labels": {"note": PLANTED}})
                    .to_string(),
            ),
        ),
    ));
    for (refuses, stand) in &stands {
        let mut said = Vec::new();
        let checked = check(stand, &asked(), &mut |line: &str| {
            said.push(line.to_string())
        })
        .await;
        if let Checked::Upgrade(plan) = &checked {
            said.push(plan_text(&asked(), plan));
            said.extend(helm_arguments(&asked(), plan));
        }
        assert_eq!(matches!(checked, Checked::Refused), *refuses, "{said:?}");
        for line in said.iter().chain(&stand.asked()) {
            assert!(!line.contains("UExBTlRFRC"), "a planted value in: {line}");
        }
        // No Secret is asked for whole: its name and managed fields alone.
        for command in stand.asked().iter().filter(|c| c.contains("secret")) {
            assert_eq!(command, SECRETS);
            assert!(!command.contains("-o json "), "{command}");
        }
    }
}

// ── The counts (step 3d) ─────────────────────────────────────────────────

/// The chart's values from the release that has the counts on.
const COUNTED_VALUES: &str = "image:\n  repository: ghcr.io/open-meridian/meridian-runtime\n  tag: \"9c5d480\"\nlake:\n  writerGroups: 1\n  databases: 1\nbor:\n  partitions: 1\n  writerGroups: 1\n  databases: 1\n";

/// A store's writer Deployment with what the chart tells it.
fn store(component: &str, environment: &[(&str, &str)]) -> serde_json::Value {
    let mut made = deployment(component, "845bd06", 1, 1);
    made["spec"]["template"]["spec"]["containers"][0]["env"] = environment
        .iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect();
    made
}

/// A running member whose runtime answers `probe`.
fn member(name: &str, component: &str) -> serde_json::Value {
    let mut made = pod(name, component, &format!("{REPO}:845bd06"), 0);
    made["status"]["phase"] = json!("Running");
    made["spec"]["containers"][0]["env"] =
        json!([{ "name": "MERIDIAN_SCRUB_INTERVAL_DAYS", "value": "7" }]);
    made
}

const BOOK_PROBE: &str =
    "kubectl exec -n meridian meridian-bor-0 -c bor -- timeout 30 meridian-bor probe";

fn setting(sets: &[&str]) -> Asked {
    Asked {
        sets: sets.iter().map(|set| set.to_string()).collect(),
        ..asked()
    }
}

async fn refused(stand: &Stand, asked: &Asked) -> String {
    let mut said = Vec::new();
    let checked = check(stand, asked, &mut |line: &str| said.push(line.to_string())).await;
    assert!(matches!(checked, Checked::Refused), "{said:?}");
    assert!(!stand.changed_anything());
    said.join("\n")
}

#[tokio::test]
async fn a_count_set_with_the_first_start_on_its_release_is_refused_upgrade_first() {
    // A book from before the counts: its Deployment names no partitions.
    let stand = healthy()
        .instead(SHOW_VALUES, Ok(COUNTED_VALUES))
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(
            WORKLOADS,
            items(vec![store("bor", &[]), store("lake", &[])]),
        )
        .json(PODS, items(vec![]));
    let said = refused(&stand, &setting(&["lake.writerGroups=2"])).await;
    assert!(
        said.contains("first start") && said.contains("lake.writerGroups=2"),
        "{said}"
    );
    assert!(
        said.contains("Upgrade first, then change the count"),
        "{said}"
    );
    assert!(said.contains("Nothing was changed."), "{said}");

    // The same upgrade without the count goes ahead.
    let mut said = Vec::new();
    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;
    assert!(matches!(checked, Checked::Upgrade(_)), "{said:?}");
}

#[tokio::test]
async fn fewer_book_partitions_is_refused_naming_each_that_holds_accounts_then_passes() {
    let stand = healthy()
        .instead(SHOW_VALUES, Ok(COUNTED_VALUES))
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(
            WORKLOADS,
            items(vec![
                store("bor", &[("MERIDIAN_BOR_PARTITIONS", "3")]),
                store("lake", &[]),
            ]),
        )
        .json(PODS, items(vec![member("meridian-bor-0", "bor")]))
        .json(
            BOOK_PROBE,
            json!({
                "component": "bor",
                "member": { "mode": "writer", "partitions": ["P0", "P1", "P2", "control"] },
                "partitions": [
                    { "partition": "P0", "group": 0, "database": 0, "accounts": 4 },
                    { "partition": "P1", "group": 0, "database": 0, "accounts": 0 },
                    { "partition": "P2", "group": 0, "database": 0, "accounts": 2 },
                ],
            }),
        );
    let said = refused(&stand, &setting(&["bor.partitions=1"])).await;
    assert!(
        said.contains(
            "bor.partitions would go from 3 to 1, and P2 (2 accounts) still holds accounts"
        ),
        "{said}"
    );
    assert!(said.contains("meridian account move"), "{said}");

    // A book whose probe says nothing of what its partitions hold: refused
    // all the same, and said.
    let silent = stand.instead(
        BOOK_PROBE,
        Ok(r#"{"component":"bor","member":{"mode":"writer","partitions":["P0","P1","P2"]}}"#),
    );
    let said = refused(&silent, &setting(&["bor.partitions=1"])).await;
    assert!(
        said.contains("what P1, P2 hold could not be read"),
        "{said}"
    );

    // Each one going emptied: the upgrade goes ahead, and says so.
    let emptied = silent.instead(
        BOOK_PROBE,
        Ok(&json!({
            "member": { "mode": "writer", "partitions": ["P0", "P1", "P2", "control"] },
            "partitions": [
                { "partition": "P0", "group": 0, "database": 0, "accounts": 6 },
                { "partition": "P1", "group": 0, "database": 0, "accounts": 0 },
                { "partition": "P2", "group": 0, "database": 0, "accounts": 0 },
            ],
        })
        .to_string()),
    );
    let mut said = Vec::new();
    let checked = check(
        &emptied,
        &setting(&["bor.partitions=1"]),
        &mut |line: &str| said.push(line.to_string()),
    )
    .await;
    assert!(matches!(checked, Checked::Upgrade(_)), "{said:?}");
    assert!(
        said.join("\n")
            .contains("bor.partitions goes from 3 to 1: P1, P2 hold no accounts"),
        "{said:?}"
    );
}

#[tokio::test]
async fn fewer_databases_is_refused_while_partitions_hold_data_there() {
    let stand = healthy()
        .instead(SHOW_VALUES, Ok(COUNTED_VALUES))
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(
            WORKLOADS,
            items(vec![
                store("bor", &[("MERIDIAN_BOR_PARTITIONS", "1")]),
                store(
                    "lake",
                    &[
                        ("MERIDIAN_WRITER_GROUPS", "2"),
                        ("MERIDIAN_LAKE_DATABASES", "2"),
                    ],
                ),
            ]),
        )
        .json(
            PODS,
            items(vec![
                member("meridian-lake-0", "lake"),
                member("meridian-lake-group-1-0", "lake-group-1"),
            ]),
        )
        .json(
            "kubectl exec -n meridian meridian-lake-0 -c lake -- timeout 30 meridian-lake probe",
            json!({ "member": { "mode": "writer", "partitions": ["control", "fx:rates"] } }),
        )
        // A group's member runs the lake's own container and binary.
        .json(
            "kubectl exec -n meridian meridian-lake-group-1-0 -c lake -- timeout 30 meridian-lake probe",
            json!({ "member": { "mode": "writer", "partitions": ["eq:bars"] } }),
        );
    // The deployment's own values keep the two groups; the databases go to 1.
    let said = refused(
        &stand,
        &setting(&["lake.writerGroups=2", "lake.databases=1"]),
    )
    .await;
    assert!(
        said.contains(
            "lake.databases would go from 2 to 1, and partitions still hold data in a database \
             past the new count: eq:bars (database 1)"
        ),
        "{said}"
    );
    assert!(said.contains("meridian partition move"), "{said}");
}

// ── Plugin shards against the deployment's standbys (step 3d) ────────────

#[tokio::test]
async fn leaving_ha_is_refused_while_a_plugin_runs_with_shards_or_a_standby() {
    let mut lake = store("lake", &[("MERIDIAN_LEASE_NAME", "meridian-lake")]);
    lake["spec"]["replicas"] = json!(2);
    let mut tiingo = store("sidecar", &[("MERIDIAN_PLUGIN_SHARDS", "2")]);
    tiingo["metadata"]["name"] = json!("meridian-plugin-tiingo");
    tiingo["metadata"]["labels"]["meridian.dev/instance"] = json!("tiingo");
    tiingo["spec"]["replicas"] = json!(3);
    let stand = healthy()
        .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
        .json(OWN_VALUES, json!({ "resilience": { "profile": "ha" } }))
        .json(WORKLOADS, items(vec![lake, tiingo]))
        .json(PODS, items(vec![]));
    let stand = stand.instead(OWN_VALUES, Ok(r#"{"resilience":{"profile":"ha"}}"#));
    let said = refused(&stand, &setting(&["resilience.profile=tolerant"])).await;
    assert!(
        said.contains("1 plugin instance still runs with them: tiingo (2 shards, a standby pod)"),
        "{said}"
    );
    assert!(
        said.contains("Stop them or relaunch them unsharded first"),
        "{said}"
    );
    // Staying ha, the upgrade goes ahead.
    let mut said = Vec::new();
    let checked = check(&stand, &asked(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await;
    assert!(matches!(checked, Checked::Upgrade(_)), "{said:?}");
}

#[test]
fn a_plugins_standby_pod_is_excused_from_readiness_never_from_the_new_template() {
    // Two shards and a standby pod: three replicas, the standby never ready.
    let sharded = |updated: u64, ready: u64, held: u64| {
        let mut made = store("sidecar", &[("MERIDIAN_PLUGIN_SHARDS", "2")]);
        made["spec"]["replicas"] = json!(3);
        made["status"] = json!({ "observedGeneration": 2, "replicas": held,
            "updatedReplicas": updated, "readyReplicas": ready, "availableReplicas": ready });
        workloads(&items(vec![made]).to_string()).remove(0)
    };
    // Its two shards ready, every pod on the new template: rolled out.
    let done = sharded(3, 2, 3);
    assert_eq!(done.unfinished, None);
    assert_eq!((done.ready, done.wanted), (2, 2));
    // A shard not ready yet is waited for, counted against its shards.
    assert_eq!(sharded(3, 1, 3).unfinished.as_deref(), Some("1 of 2 ready"));
    // The standby still on the old template is waited for too.
    assert_eq!(
        sharded(2, 2, 3).unfinished.as_deref(),
        Some("2 of 3 on the new template")
    );
    // An old pod not yet gone.
    assert_eq!(
        sharded(3, 2, 4).unfinished.as_deref(),
        Some("old pods are still being replaced")
    );
    // A workload that says no shard count waits for every replica, as ever.
    let mut plain = deployment("dashboard", "9c5d480", 2, 3);
    plain["spec"]["replicas"] = json!(3);
    plain["status"]["replicas"] = json!(3);
    let plain = workloads(&items(vec![plain]).to_string()).remove(0);
    assert_eq!(plain.unfinished.as_deref(), Some("2 of 3 ready"));
}

const SETS_AND_CLAIMS: &str = "kubectl get statefulsets,persistentvolumeclaims -n meridian -l app.kubernetes.io/instance=meridian -o json";
const BROKER: &str = "meridian-meridian-runtime-broker";

/// A broker StatefulSet as the chart makes it: the set without JetStream
/// selected by the component alone, the JetStream set by its name as well.
fn broker_set(name: &str) -> serde_json::Value {
    let mut selected =
        json!({"app.kubernetes.io/instance": "meridian", "meridian.dev/component": "broker"});
    if name.ends_with("-jetstream") {
        selected["meridian.dev/broker-set"] = json!(name);
    }
    json!({"kind": "StatefulSet", "metadata": {"name": name},
           "spec": {"selector": {"matchLabels": selected}}})
}

fn claim(name: &str) -> serde_json::Value {
    json!({"kind": "PersistentVolumeClaim", "metadata": {"name": name}})
}

/// Every claim the release has: the JetStream set's three, the database's,
/// a plugin's, another set's whose name begins as the broker's does, and
/// one that is not a server's.
fn claims() -> Vec<serde_json::Value> {
    vec![
        claim(&format!("jetstream-{BROKER}-jetstream-0")),
        claim(&format!("jetstream-{BROKER}-jetstream-1")),
        claim(&format!("jetstream-{BROKER}-jetstream-2")),
        claim("data-meridian-meridian-runtime-database-0"),
        claim("data-meridian-meridian-runtime-database-1"),
        claim("data-plugin-coinbase-1-0"),
        claim(&format!("jetstream-{BROKER}-jetstream-archive-0")),
        claim(&format!("jetstream-{BROKER}-jetstream-")),
    ]
}

/// Item 191 (ruled 2026-11-19): where the broker runs without its
/// JetStream set, the claims that set's servers left are the ones deleted,
/// and nothing else -- never a database's or a plugin's, never another
/// set's; where the set is there, or the release brings no broker, none.
#[test]
fn the_jetstream_sets_claims_are_left_only_where_the_set_is_not_there() {
    let database = json!({"kind": "StatefulSet", "metadata": {"name": "meridian-meridian-runtime-database"},
                          "spec": {"selector": {"matchLabels": {"meridian.dev/component": "database"}}}});
    let tolerant = items([vec![broker_set(BROKER), database.clone()], claims()].concat());
    assert_eq!(
        jetstream_claims_left(&tolerant.to_string()).unwrap(),
        [0, 1, 2].map(|n| format!("jetstream-{BROKER}-jetstream-{n}"))
    );
    let ha = items(
        [
            vec![broker_set(&format!("{BROKER}-jetstream")), database.clone()],
            claims(),
        ]
        .concat(),
    );
    assert!(
        jetstream_claims_left(&ha.to_string()).unwrap().is_empty(),
        "the set is there: its claims are its own"
    );
    let switching = items(
        [
            vec![
                broker_set(BROKER),
                broker_set(&format!("{BROKER}-jetstream")),
            ],
            claims(),
        ]
        .concat(),
    );
    assert!(
        jetstream_claims_left(&switching.to_string())
            .unwrap()
            .is_empty(),
        "both sets there, a switch under way: the JetStream set's claims are its own"
    );
    let brought_none = items([vec![database], claims()].concat());
    assert!(
        jetstream_claims_left(&brought_none.to_string())
            .unwrap()
            .is_empty(),
        "no broker of the release's"
    );
    assert!(
        jetstream_claims_left("not json").is_err(),
        "a listing it cannot read is never an empty one"
    );
}

/// An upgrade deletes the JetStream set's leftover claims before it
/// applies -- a switch to ha starts JetStream afresh -- and, the set gone
/// with the upgrade, after: a switch to tolerant leaves none, the set
/// deleted in the same upgrade that first gives it its retention policy
/// included. The delete before waits, bounded, until they are gone (item
/// 191's review, finding 6): a set the upgrade makes never finds one still
/// going.
#[tokio::test]
async fn an_upgrade_deletes_the_claims_jetstream_left_before_and_after_it_applies() {
    let servers = [0, 1, 2]
        .map(|n| format!("jetstream-{BROKER}-jetstream-{n}"))
        .join(" ");
    let waiting =
        format!("kubectl delete pvc -n meridian --ignore-not-found --wait --timeout=60s {servers}");
    let deleting =
        format!("kubectl delete pvc -n meridian --ignore-not-found --wait=false {servers}");
    let left = items([vec![broker_set(BROKER)], claims()].concat());
    let stand = upgrading()
        .json(SETS_AND_CLAIMS, left.clone())
        .json(SETS_AND_CLAIMS, left)
        .answering(&waiting, Ok("deleted"))
        .answering(&deleting, Ok("deleted"));
    let plan = planned(&stand).await;
    let mut said = Vec::new();
    let report = apply(&stand, &asked(), &plan, &pace(), &mut |line: &str| {
        said.push(line.to_string())
    })
    .await
    .unwrap_or_else(|failed| panic!("{failed}\n{said:?}"));
    let asked_for = stand.asked();
    let at = |command: &str| asked_for.iter().position(|asked| asked == command);
    let upgraded = at(UPGRADE).expect("upgraded");
    let deleted: Vec<usize> = asked_for
        .iter()
        .enumerate()
        .filter(|(_, asked)| asked.starts_with("kubectl delete pvc"))
        .map(|(n, _)| n)
        .collect();
    assert_eq!(deleted.len(), 2, "{asked_for:#?}");
    assert!(
        deleted[0] < upgraded && deleted[1] > upgraded,
        "{asked_for:#?}"
    );
    assert_eq!(
        (
            asked_for[deleted[0]].as_str(),
            asked_for[deleted[1]].as_str()
        ),
        (waiting.as_str(), deleting.as_str()),
        "only the JetStream set's claims, waited for before: {asked_for:#?}"
    );
    assert!(report.not_cleaned.is_empty(), "{:?}", report.not_cleaned);
    assert!(
        said.join("\n")
            .contains("JetStream starts afresh when ha is taken again"),
        "{said:?}"
    );

    // The set there: nothing deleted.
    let ha = items([vec![broker_set(&format!("{BROKER}-jetstream"))], claims()].concat());
    let stand = upgrading().json(SETS_AND_CLAIMS, ha);
    let plan = planned(&stand).await;
    apply(&stand, &asked(), &plan, &pace(), &mut |_: &str| {})
        .await
        .unwrap();
    assert!(
        !stand
            .asked()
            .iter()
            .any(|asked| asked.starts_with("kubectl delete pvc")),
        "{:#?}",
        stand.asked()
    );

    // Found and not deleted before an upgrade that brings JetStream:
    // refused, nothing changed.
    let found = items([vec![broker_set(BROKER)], claims()].concat()).to_string();
    let stand = moving_to_ha()
        .instead(SETS_AND_CLAIMS, Ok(&found))
        .answering(&waiting, Err("timed out waiting for the condition"));
    let to_ha = with_sets(&["resilience.profile=ha"]);
    let plan = match check(&stand, &to_ha, &mut |_: &str| {}).await {
        Checked::Upgrade(plan) => *plan,
        _ => panic!("refused"),
    };
    let failed = apply(&stand, &to_ha, &plan, &pace(), &mut |_: &str| {})
        .await
        .unwrap_err();
    assert!(
        failed.contains("could not be deleted") && failed.contains("Nothing else was changed"),
        "{failed}"
    );
    assert!(!stand.asked().contains(&TO_HA.to_string()));

    // Found and not deleted before an upgrade that brings none: it goes
    // on, and says so with what was not cleaned up.
    let stand = upgrading()
        .json(
            SETS_AND_CLAIMS,
            items([vec![broker_set(BROKER)], claims()].concat()),
        )
        .answering(&waiting, Err("forbidden"))
        .answering(&deleting, Ok("deleted"));
    let plan = planned(&stand).await;
    let report = apply(&stand, &asked(), &plan, &pace(), &mut |_: &str| {})
        .await
        .unwrap();
    assert!(stand.asked().contains(&UPGRADE.to_string()));
    assert!(
        report
            .not_cleaned
            .iter()
            .any(|said| said.contains("could not be deleted: forbidden")),
        "{:?}",
        report.not_cleaned
    );
}

/// Item 191's review, finding 6: an upgrade that gives the broker its
/// JetStream set (`ha`) and cannot list, or read, the claims a set before
/// it left stops before it changes anything: JetStream would start on
/// them, its old state or its old stream.
#[tokio::test]
async fn an_upgrade_to_ha_that_cannot_list_jetstreams_left_claims_stops_before_it_changes_anything()
{
    for answer in [Err("the server could not be reached"), Ok("not json")] {
        let stand = moving_to_ha().instead(SETS_AND_CLAIMS, answer);
        let asked = with_sets(&["resilience.profile=ha"]);
        let plan = match check(&stand, &asked, &mut |_: &str| {}).await {
            Checked::Upgrade(plan) => *plan,
            _ => panic!("refused"),
        };
        let failed = apply(&stand, &asked, &plan, &pace(), &mut |_: &str| {})
            .await
            .err();
        assert!(
            failed
                .as_deref()
                .is_some_and(|failed| failed.contains("Nothing else was changed")),
            "{answer:?}: {failed:?}"
        );
        assert!(
            !stand.asked().contains(&TO_HA.to_string()),
            "{answer:?}: upgraded: {:#?}",
            stand.asked()
        );
    }
}

/// Item 191's review, finding 6: an upgrade that brings no JetStream set
/// and cannot list the claims one left goes on, and says so with what was
/// not cleaned up -- once, though both the delete before it and the one
/// after the rollout could not list them.
#[tokio::test]
async fn an_upgrade_without_jetstream_that_cannot_list_its_left_claims_says_so_with_what_was_not_cleaned(
) {
    let stand = upgrading().answering(SETS_AND_CLAIMS, Err("forbidden"));
    let plan = planned(&stand).await;
    let report = apply(&stand, &asked(), &plan, &pace(), &mut |_: &str| {})
        .await
        .unwrap();
    assert!(stand.asked().contains(&UPGRADE.to_string()));
    let said: Vec<&String> = report
        .not_cleaned
        .iter()
        .filter(|said| said.contains("JetStream volumes") && said.contains("could not be listed"))
        .collect();
    assert_eq!(said.len(), 1, "{:#?}", report.not_cleaned);
}

/// Whether an upgrade gives the broker its JetStream set, as the chart
/// decides it: `broker.jetstream.replicas` where set, else the `ha`
/// profile.
#[test]
fn jetstream_is_brought_as_the_chart_decides_it() {
    assert!(jetstream_in(&json!({"resilience": {"profile": "ha"}})));
    assert!(!jetstream_in(
        &json!({"resilience": {"profile": "tolerant"}})
    ));
    assert!(!jetstream_in(&json!({})));
    assert!(!jetstream_in(
        &json!({"resilience": {"profile": "ha"}, "broker": {"jetstream": {"replicas": 0}}})
    ));
    assert!(jetstream_in(
        &json!({"resilience": {"profile": "tolerant"}, "broker": {"jetstream": {"replicas": 3}}})
    ));
    assert!(jetstream_in(
        &json!({"broker": {"jetstream": {"replicas": "3"}}})
    ));
}
