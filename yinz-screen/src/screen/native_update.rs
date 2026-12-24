use super::Screen;
use std::sync::Arc;
use yinz_bus::native_update::{Baseline, ProjectionFailure, Receipt, ScreenWork};
use yinz_runtime::errors::prelude::*;
use yinz_terminal::panes::grid::ProvisionalTextBudget;
use yinz_types::internal_ids::ClientId;
use yinz_types::update_client::NativeProjectionRefusalReason;

impl Screen {
    pub(super) fn native_update(&self, work: ScreenWork) {
        match work {
            ScreenWork::Receipt {
                operation,
                source,
                result,
            } => {
                result.finish(
                    self.provisional_receipt(&operation, source)
                        .map_err(|e| e.to_string()),
                );
            },
            ScreenWork::Project {
                receipt,
                measurement,
                permit,
                result,
            } => {
                let projected = (|| {
                    anyhow::ensure!(
                        permit.current_measurement(measurement.revision),
                        "provisional measurement is stale"
                    );
                    let grant = permit.grant.as_ref().context("missing provisional grant")?;
                    let current =
                        self.provisional_receipt(&grant.operation, grant.source_client)?;
                    anyhow::ensure!(
                        Arc::ptr_eq(&receipt.epoch, &current.epoch)
                            && receipt.tab == current.tab
                            && receipt.pane == current.pane,
                        "migration receipt was replaced"
                    );
                    anyhow::ensure!(measurement.is_valid(), "invalid provisional viewport");
                    let tab = self
                        .core
                        .tabs
                        .get(&receipt.tab)
                        .context("missing migrated tab")?;
                    let frame = tab.provisional_snapshot(
                        receipt.pane,
                        &receipt.mapping,
                        measurement.size(),
                    )?;
                    Ok(Baseline {
                        tab: receipt.tab,
                        pane: receipt.pane,
                        frame,
                    })
                })();
                #[cfg(feature = "native-update-test-support")]
                if let Some(grant) = &permit.grant {
                    test_clock::projected(&grant.operation, measurement.revision);
                }
                result.finish(projected.map_err(|error: anyhow::Error| {
                    error
                        .downcast_ref::<NativeProjectionRefusalReason>()
                        .copied()
                        .map_or(ProjectionFailure::Failed, ProjectionFailure::Refused)
                }));
            },
        }
    }

    fn provisional_receipt(&self, operation: &str, source: ClientId) -> Result<Receipt> {
        let epoch = self
            .transfer
            .native_epoch
            .as_ref()
            .filter(|epoch| epoch.live())
            .context("migration has no live native receipt")?;
        let (_, inventory, mapping) = self
            .transfer
            .completed_migration
            .as_ref()
            .filter(|(finished, _, _)| finished == operation)
            .context("migration has not finished")?;
        let focus = inventory
            .clients
            .iter()
            .find(|focus| focus.client_id == source)
            .context("original client is absent from the frozen migration")?;
        let tab = mapping
            .tabs
            .iter()
            .find(|(from, _)| Some(*from) == focus.tab_id)
            .map(|(_, to)| *to)
            .context("original client has no mapped tab")?;
        let pane = mapping
            .panes
            .iter()
            .find(|(from, _)| Some(*from) == focus.pane_id)
            .map(|(_, to)| *to)
            .context("original client has no mapped pane")?;
        anyhow::ensure!(
            self.core
                .tabs
                .get(&tab)
                .is_some_and(|tab| tab.has_provisional_focus(pane)),
            "mapped client focus is unavailable"
        );
        Ok(Receipt {
            epoch: epoch.clone(),
            source_instance: inventory.instance_id.clone(),
            mapping: Arc::new(mapping.clone()),
            source,
            tab,
            pane,
        })
    }

    pub(super) fn revoke_provisional_epoch(&mut self) {
        if let Some(epoch) = self.transfer.native_epoch.take() {
            epoch.revoke();
        }
        self.disarm_provisional_text();
    }

    pub(super) fn disarm_provisional_text(&mut self) {
        if self.transfer.native_capture.take().is_some() {
            for tab in self.core.tabs.values_mut() {
                for pane in tab.get_all_pane_ids() {
                    if let Some(terminal) = tab.get_terminal_mut(pane) {
                        terminal.set_provisional_text_budget(None);
                    }
                }
            }
        }
    }

    pub(super) fn provisional_adoption_budget(
        &self,
        operation: &str,
        source_instance: &str,
    ) -> Option<ProvisionalTextBudget> {
        let senders = &self.core.bus.senders;
        let paths = &senders.context().ok()?.paths;
        let socket = senders.session_ownership.as_ref()?.upgrade()?.socket_path();
        let endpoint = yinz_runtime::session_update::canonical_socket(&socket).ok()?;
        let identity = yinz_types::session_update::ServerIdentity {
            server_pid: std::process::id(),
            server_instance: yinz_bus::agent_launch::server_instance().to_owned(),
        };
        let evidence = yinz_runtime::session_update::ForwardUpdateEvidence::read(
            paths.data_dir(),
            operation,
            &identity,
            source_instance,
        )
        .ok()?;
        if endpoint != evidence.replacement_socket && endpoint != evidence.public_socket() {
            return None;
        }
        #[cfg(feature = "native-update-test-support")]
        if let Some(budget) = test_clock::budget(operation) {
            return Some(budget);
        }
        Some(ProvisionalTextBudget::default())
    }
}

/// Per-operation fixture clock for the production synchronized-output transition.
/// A separately compiled server test can lengthen the first lock on its own
/// adopted grids without holding the Screen thread or changing other sessions.
#[cfg(feature = "native-update-test-support")]
pub mod test_clock {
    use super::*;
    use std::{
        collections::HashMap,
        sync::{LazyLock, Mutex},
        time::Duration,
    };

    type Observer = Arc<dyn Fn(bool, bool) + Send + Sync>;

    #[derive(Clone)]
    struct Fixture {
        timeout: Duration,
        observe: Observer,
        projected: Arc<dyn Fn(u64) + Send + Sync>,
        backlogged_bootstrap: ClientId,
    }

    static FIXTURES: LazyLock<Mutex<HashMap<String, Fixture>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub struct Registration(String);

    impl Drop for Registration {
        fn drop(&mut self) {
            if let Ok(mut fixtures) = FIXTURES.lock() {
                fixtures.remove(&self.0);
            }
        }
    }

    pub fn install(
        operation: String,
        timeout: Duration,
        backlogged_bootstrap: ClientId,
        observe: Observer,
        projected: Arc<dyn Fn(u64) + Send + Sync>,
    ) -> Registration {
        FIXTURES.lock().unwrap_or_else(|e| e.into_inner()).insert(
            operation.clone(),
            Fixture {
                timeout,
                observe,
                projected,
                backlogged_bootstrap,
            },
        );
        Registration(operation)
    }

    pub(super) fn budget(operation: &str) -> Option<ProvisionalTextBudget> {
        let fixture = FIXTURES.lock().ok()?.get(operation)?.clone();
        Some(ProvisionalTextBudget::with_test_sync_output(
            fixture.timeout,
            fixture.observe,
        ))
    }

    pub(super) fn projected(operation: &str, revision: u64) {
        let observer = FIXTURES.lock().ok().and_then(|fixtures| {
            fixtures
                .get(operation)
                .map(|fixture| fixture.projected.clone())
        });
        if let Some(observer) = observer {
            observer(revision);
        }
    }

    pub(in crate::screen) fn bootstrap_is_backlogged(client: ClientId) -> bool {
        FIXTURES.lock().is_ok_and(|fixtures| {
            fixtures
                .values()
                .any(|fixture| fixture.backlogged_bootstrap == client)
        })
    }
}
