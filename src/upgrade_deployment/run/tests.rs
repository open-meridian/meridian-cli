//! The wait after `helm upgrade` over a release that cannot be listed, with
//! the upgrade's own stand (`super::super::tests`).

use std::time::Duration;

use std::sync::atomic::{AtomicBool, Ordering};

use super::super::tests::{asked, deployment, healthy, items, job, listed, planned, Stand};
use super::*;
use crate::doctor::{Answered, Failure};

const LIST: &str = "helm list --namespace meridian --filter ^meridian$ --deployed --failed --pending --uninstalling -o json";
const WORKLOADS: &str = "kubectl get deployments,statefulsets,replicasets -n meridian -l app.kubernetes.io/instance=meridian -o json";
const PODS: &str = "kubectl get pods -n meridian -l app.kubernetes.io/instance=meridian -o json";
const JOBS: &str = "kubectl get jobs -n meridian -l app.kubernetes.io/instance=meridian -o json";
const UPGRADE: &str = "helm upgrade meridian oci://ghcr.io/open-meridian/charts/meridian-runtime --version 0.1.182 --namespace meridian --reset-then-reuse-values --timeout 10m";
const UNAVAILABLE: &str =
    "Error from server (ServiceUnavailable): the server is currently unable to handle the request";

/// A cluster whose API server answers every list until `helm upgrade` is
/// applied and not `unread` after it.
struct AwayAfterTheUpgrade {
    stand: Stand,
    unread: &'static str,
    upgraded: AtomicBool,
}

#[async_trait::async_trait]
impl Machine for AwayAfterTheUpgrade {
    async fn run(&self, program: &str, arguments: &[&str]) -> Result<String, Failure> {
        let command = format!("{program} {}", arguments.join(" "));
        if command == self.unread && self.upgraded.load(Ordering::SeqCst) {
            return Err(Failure::Said(UNAVAILABLE.into()));
        }
        if command == UPGRADE {
            self.upgraded.store(true, Ordering::SeqCst);
        }
        self.stand.run(program, arguments).await
    }
    async fn fetch(&self, url: &str, headers: &[(&str, &str)]) -> Result<Answered, String> {
        self.stand.fetch(url, headers).await
    }
    fn now_s(&self) -> u64 {
        self.stand.now_s()
    }
    async fn run_with_input(
        &self,
        program: &str,
        arguments: &[&str],
        input: &str,
    ) -> Result<String, Failure> {
        self.stand.run_with_input(program, arguments, input).await
    }
}

#[tokio::test]
async fn a_release_that_cannot_be_listed_is_not_read_and_the_upgrade_is_not_called_done() {
    // Read whole, the release has nothing left to wait for. Each list in
    // turn is not read after `helm upgrade`, the other two read.
    for unread in [JOBS, WORKLOADS, PODS] {
        let stand = healthy()
            .json(LIST, listed(7, "deployed", "0.1.180", "845bd06"))
            .json(LIST, listed(8, "deployed", "0.1.182", "9c5d480"))
            .answering(UPGRADE, Ok("upgraded"))
            .json(
                WORKLOADS,
                items(vec![deployment("street", "845bd06", 1, 1)]),
            )
            .json(PODS, items(vec![]))
            .json(
                JOBS,
                items(vec![job(
                    "meridian-meridian-runtime-migrate-8",
                    Some("Complete"),
                )]),
            );
        let plan = planned(&stand).await;
        let away = AwayAfterTheUpgrade {
            stand,
            unread,
            upgraded: AtomicBool::new(false),
        };
        let pace = Pace {
            poll: Duration::from_millis(1),
            timeout: Duration::from_millis(30),
        };
        let failed = apply(&away, &asked(), &plan, &pace, &mut |_: &str| {})
            .await
            .expect_err("a list not read is no release with nothing left to wait for");
        let what = unread.split(' ').nth(2).unwrap();
        assert!(
            failed.contains(&format!(
                "after 10m, can't tell whether every component is on its new template: `kubectl \
                 get {what}` could not be read ({UNAVAILABLE})"
            )),
            "{unread}: {failed}"
        );
        assert!(failed.contains("Revision 8 is applied"), "{failed}");
    }
}
