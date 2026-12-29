use std::path::PathBuf;
use std::sync::Arc;

use crate::config::ConfiguredSource;
use crate::data::CatalogSnapshot;
use crate::data::worker::{
    Generation, ReadConcurrencyGate, ReadEvent, ReadEventReceiver, ReadKind, ReadRequest,
    ReadSnapshot, ReadWorker, WorkerClosed,
};
use crate::domain::DataSourceId;
#[cfg(all(feature = "desktop", target_os = "macos"))]
use seex::MetricKey;
use seex::ProjectId;

const MAX_CONCURRENT_SOURCE_READS: usize = 4;

/// Viewer-owned lifecycle state for one imported native source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceStatus {
    Dormant,
    Loading,
    Ready,
    Failed(String),
}

/// Persistent metadata and current health for one imported native source.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedSource {
    pub source_id: DataSourceId,
    pub root_path: PathBuf,
    pub project_allowlist: Vec<ProjectId>,
    pub status: SourceStatus,
    pub catalog: CatalogSnapshot,
}

impl ImportedSource {
    pub fn contains_run(&self, run: &crate::domain::RunRef) -> bool {
        self.source_id == run.source_id
            && self.catalog.runs.iter().any(|candidate| {
                candidate.project_id == run.project_id && candidate.run_id == run.run_id
            })
    }
}

struct SourceEntry {
    source: ImportedSource,
    worker: Option<ReadWorker>,
    // A worker coalesces discovery by source. Superseded requests may never reply.
    catalog_request: Option<(Generation, Option<ProjectId>)>,
}

/// Retains imported sources and bounds native reads across their workers.
pub struct SourceRegistry {
    entries: Vec<SourceEntry>,
    gate: Arc<ReadConcurrencyGate>,
}

impl Default for SourceRegistry {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            gate: Arc::new(ReadConcurrencyGate::new(MAX_CONCURRENT_SOURCE_READS)),
        }
    }
}

impl SourceRegistry {
    #[cfg(all(feature = "test-support", target_os = "macos"))]
    pub(crate) fn shutdown_for_tests(&mut self) {
        for worker in self
            .entries
            .iter_mut()
            .filter_map(|entry| entry.worker.as_mut())
        {
            worker.shutdown_for_tests();
        }
    }

    #[cfg(all(feature = "desktop", target_os = "macos"))]
    pub(crate) fn snapshot(&self) -> Arc<[ImportedSource]> {
        self.entries
            .iter()
            .map(|entry| entry.source.clone())
            .collect()
    }

    /// Installs or replaces one validated configured Source by stable alias.
    pub fn configure(&mut self, configured: ConfiguredSource) -> DataSourceId {
        let source_id = DataSourceId::from_alias(&configured.alias);
        let source = ImportedSource {
            source_id: source_id.clone(),
            root_path: configured.root_path,
            project_allowlist: configured.projects,
            status: SourceStatus::Dormant,
            catalog: CatalogSnapshot {
                projects: Vec::new(),
                runs: Vec::new(),
                metric_keys: Vec::new(),
            },
        };
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.source.source_id == source_id)
        {
            entry.source = source;
            entry.worker = None;
            entry.catalog_request = None;
        } else {
            self.entries.push(SourceEntry {
                source,
                worker: None,
                catalog_request: None,
            });
        }
        source_id
    }

    pub fn sources(&self) -> impl ExactSizeIterator<Item = &ImportedSource> {
        self.entries.iter().map(|entry| &entry.source)
    }

    pub fn source(&self, source_id: &DataSourceId) -> Option<&ImportedSource> {
        self.entry(source_id).map(|entry| &entry.source)
    }

    pub fn mark_unavailable(&mut self, source_id: &DataSourceId, message: String) {
        if let Ok(entry) = self.entry_mut(source_id) {
            entry.source.status = SourceStatus::Failed(message);
        }
    }

    /// Removes viewer ownership without touching the native source path.
    pub fn remove(&mut self, source_id: &DataSourceId) -> Option<ImportedSource> {
        let index = self
            .entries
            .iter()
            .position(|entry| &entry.source.source_id == source_id)?;
        Some(self.entries.remove(index).source)
    }

    /// Lazily starts the source worker and returns its event stream once.
    ///
    /// # Errors
    ///
    /// Returns [`SourceRegistryError`] if the source is unknown or its worker
    /// thread cannot be started.
    pub fn activate(
        &mut self,
        source_id: &DataSourceId,
    ) -> Result<Option<ReadEventReceiver>, SourceRegistryError> {
        let gate = Arc::clone(&self.gate);
        let entry = self.entry_mut(source_id)?;
        if entry.worker.is_some() {
            return Ok(None);
        }
        entry.source.status = SourceStatus::Loading;
        let mut worker =
            ReadWorker::spawn_with_gate(&entry.source.root_path, gate).map_err(|error| {
                entry.source.status = SourceStatus::Failed(error.to_string());
                SourceRegistryError::WorkerStart {
                    source_id: source_id.clone(),
                    error,
                }
            })?;
        let events = worker.take_event_receiver().ok_or_else(|| {
            entry.source.status = SourceStatus::Failed("worker event stream is missing".to_owned());
            SourceRegistryError::MissingEventStream(source_id.clone())
        })?;
        entry.worker = Some(worker);
        Ok(Some(events))
    }

    /// Queues one request on an activated source worker.
    ///
    /// # Errors
    ///
    /// Returns [`SourceRegistryError`] if the source is unknown, inactive, or
    /// no longer accepts work.
    pub fn submit(
        &mut self,
        source_id: &DataSourceId,
        generation: Generation,
        mut request: ReadRequest,
    ) -> Result<(), SourceRegistryError> {
        let entry = self.entry_mut(source_id)?;
        let Some(worker) = entry.worker.as_ref() else {
            return Err(SourceRegistryError::Inactive(source_id.clone()));
        };
        if let ReadRequest::Discover(discovery) = &mut request {
            if entry
                .catalog_request
                .as_ref()
                .is_some_and(|(pending, _)| *pending > generation)
            {
                return Ok(());
            }
            if !entry.source.project_allowlist.is_empty() {
                discovery.project_allowlist = Some(entry.source.project_allowlist.clone());
            }
            entry.source.status = SourceStatus::Loading;
            entry.source.catalog.metric_keys.clear();
            entry.catalog_request = Some((generation, discovery.project_id.clone()));
        }
        worker
            .submit(source_id.clone(), generation, request)
            .map_err(|error| {
                entry.source.status = SourceStatus::Failed(error.to_string());
                SourceRegistryError::WorkerClosed {
                    source_id: source_id.clone(),
                    error,
                }
            })
    }

    #[cfg(all(feature = "desktop", target_os = "macos"))]
    pub(crate) fn cancel(
        &self,
        source_id: &DataSourceId,
        generation: Generation,
        kind: ReadKind,
        metric_key: &MetricKey,
    ) {
        let Some(worker) = self
            .entry(source_id)
            .and_then(|entry| entry.worker.as_ref())
        else {
            return;
        };
        worker.cancel(source_id.clone(), generation, kind, metric_key);
    }

    /// Only the latest discovery controls the catalog and Source health. A
    /// failed panel is reported by the panel coordinator, not a catalog outage.
    pub fn apply_event(&mut self, event: &ReadEvent) -> bool {
        let Ok(entry) = self.entry_mut(&event.source_id) else {
            return false;
        };
        let Some((generation, project)) = &entry.catalog_request else {
            return false;
        };
        if event.kind != ReadKind::Catalog || event.generation != *generation {
            return false;
        }
        entry.source.status = match &event.result {
            Ok(ReadSnapshot::Catalog(snapshot)) => {
                merge_catalog(&mut entry.source.catalog, snapshot, project.as_ref());
                SourceStatus::Ready
            }
            Err(error) => SourceStatus::Failed(error.to_string()),
            Ok(_) => return false,
        };
        entry.catalog_request = None;
        true
    }

    fn entry(&self, source_id: &DataSourceId) -> Option<&SourceEntry> {
        self.entries
            .iter()
            .find(|entry| &entry.source.source_id == source_id)
    }

    fn entry_mut(
        &mut self,
        source_id: &DataSourceId,
    ) -> Result<&mut SourceEntry, SourceRegistryError> {
        self.entries
            .iter_mut()
            .find(|entry| &entry.source.source_id == source_id)
            .ok_or_else(|| SourceRegistryError::UnknownSource(source_id.clone()))
    }
}

fn merge_catalog(
    retained: &mut CatalogSnapshot,
    snapshot: &CatalogSnapshot,
    project_id: Option<&ProjectId>,
) {
    retained.projects.clone_from(&snapshot.projects);
    if let Some(project_id) = project_id {
        retained.runs.retain(|run| {
            snapshot
                .projects
                .iter()
                .any(|project| project.project_id == run.project_id)
                && &run.project_id != project_id
        });
    } else {
        retained.runs.clear();
    }
    retained.runs.extend(snapshot.runs.iter().cloned());
    retained.metric_keys.clone_from(&snapshot.metric_keys);
}

/// Failures while coordinating an imported source.
#[derive(Debug, thiserror::Error)]
pub enum SourceRegistryError {
    #[error("source {0} is not imported")]
    UnknownSource(DataSourceId),
    #[error("source {0} has not been activated")]
    Inactive(DataSourceId),
    #[error("failed to start worker for source {source_id}: {error}")]
    WorkerStart {
        source_id: DataSourceId,
        #[source]
        error: std::io::Error,
    },
    #[error("worker for source {0} has no event stream")]
    MissingEventStream(DataSourceId),
    #[error("worker for source {source_id} is closed: {error}")]
    WorkerClosed {
        source_id: DataSourceId,
        #[source]
        error: WorkerClosed,
    },
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use seex::{Project, ProjectId};
    use seex::{Run, RunId, RunStatus};

    use crate::config::ConfiguredSource;
    use crate::data::CatalogSnapshot;
    use crate::data::worker::{ReadKind, ReadSnapshot};
    use crate::domain::SourceAlias;

    use super::{
        DataSourceId, Generation, ReadEvent, ReadRequest, SourceRegistry, SourceRegistryError,
        SourceStatus, merge_catalog,
    };

    fn configured_source(alias: &str, path: &Path) -> ConfiguredSource {
        ConfiguredSource {
            alias: SourceAlias::new(alias).expect("test alias should be valid"),
            root_path: path.to_path_buf(),
            projects: vec![ProjectId::from_string("project")],
        }
    }

    #[test]
    fn configured_sources_are_retained_ordered_and_lazy() {
        let mut registry = SourceRegistry::default();
        let first = registry.configure(configured_source("first", Path::new("first")));
        registry.configure(configured_source("second", Path::new("second")));
        registry.configure(configured_source("first", Path::new("first")));

        assert_eq!(
            registry
                .sources()
                .map(|source| (&source.source_id, &source.status))
                .collect::<Vec<_>>(),
            [
                (&first, &SourceStatus::Dormant),
                (
                    &DataSourceId::new("second").expect("test alias should be valid"),
                    &SourceStatus::Dormant
                ),
            ]
        );
        assert!(registry.entries.iter().all(|entry| entry.worker.is_none()));
    }

    #[test]
    fn configured_source_keeps_alias_identity_when_its_path_changes() {
        let mut registry = SourceRegistry::default();
        let alias = SourceAlias::new("research").expect("test alias should be valid");
        let source_id = registry.configure(ConfiguredSource {
            alias: alias.clone(),
            root_path: Path::new("first").to_path_buf(),
            projects: vec![ProjectId::from_string("project-1")],
        });
        let configured_again = registry.configure(ConfiguredSource {
            alias,
            root_path: Path::new("second").to_path_buf(),
            projects: vec![ProjectId::from_string("project-2")],
        });

        assert_eq!(
            source_id,
            DataSourceId::new("research").expect("test alias should be valid")
        );
        assert_eq!(configured_again, source_id);
        assert_eq!(registry.entries.len(), 1);
        assert_eq!(registry.entries[0].source.root_path, Path::new("second"));
        assert_eq!(
            registry.entries[0].source.project_allowlist[0].as_str(),
            "project-2"
        );
        assert!(registry.entries[0].worker.is_none());
    }

    #[test]
    fn submitting_to_a_dormant_source_is_explicit() {
        let mut registry = SourceRegistry::default();
        let source_id = registry.configure(configured_source("missing", Path::new("missing")));

        let error = registry
            .submit(
                &source_id,
                Generation(1),
                ReadRequest::Discover(Default::default()),
            )
            .expect_err("dormant source should reject direct submission");

        assert!(matches!(error, SourceRegistryError::Inactive(id) if id == source_id));
    }

    #[test]
    fn activation_starts_a_worker_without_opening_the_catalog() {
        let mut registry = SourceRegistry::default();
        let source_id = registry.configure(configured_source("missing", Path::new("missing")));

        let events = registry
            .activate(&source_id)
            .expect("worker thread should start")
            .expect("first activation should return its event stream");

        assert_eq!(
            registry.source(&source_id).map(|source| &source.status),
            Some(&SourceStatus::Loading)
        );
        drop(events);
        assert!(
            registry
                .activate(&source_id)
                .expect("active source should remain valid")
                .is_none()
        );
    }

    #[test]
    fn events_update_only_their_matching_source_status() {
        let root = tempfile::tempdir().unwrap();
        let mut registry = SourceRegistry::default();
        let first = registry.configure(configured_source("first", root.path()));
        let second = registry.configure(configured_source("second", Path::new("second")));

        let _events = registry.activate(&first).unwrap();
        registry
            .submit(
                &first,
                Generation(1),
                ReadRequest::Discover(Default::default()),
            )
            .unwrap();
        registry.apply_event(&ReadEvent {
            source_id: first.clone(),
            generation: Generation(1),
            kind: ReadKind::Catalog,
            metric_key: None,
            result: Ok(ReadSnapshot::Catalog(CatalogSnapshot {
                projects: Vec::new(),
                runs: Vec::new(),
                metric_keys: Vec::new(),
            })),
        });

        assert_eq!(
            registry.source(&first).map(|source| &source.status),
            Some(&SourceStatus::Ready)
        );
        assert_eq!(
            registry.source(&second).map(|source| &source.status),
            Some(&SourceStatus::Dormant)
        );
    }

    #[test]
    fn a_superseded_catalog_cannot_publish_stale_metric_choices() {
        let root = tempfile::tempdir().unwrap();
        let mut registry = SourceRegistry::default();
        let id = registry.configure(configured_source("local", root.path()));
        let _events = registry.activate(&id).unwrap();
        for generation in [1, 2] {
            registry
                .submit(
                    &id,
                    Generation(generation),
                    ReadRequest::Discover(Default::default()),
                )
                .unwrap();
        }
        let catalog = |generation, key: &str| ReadEvent {
            source_id: id.clone(),
            generation: Generation(generation),
            kind: ReadKind::Catalog,
            metric_key: None,
            result: Ok(ReadSnapshot::Catalog(CatalogSnapshot {
                projects: Vec::new(),
                runs: Vec::new(),
                metric_keys: vec![seex::MetricKey::from_string(key)],
            })),
        };
        assert!(!registry.apply_event(&catalog(1, "old")));
        let source = registry.source(&id).unwrap();
        assert_eq!(source.status, SourceStatus::Loading);
        assert!(source.catalog.metric_keys.is_empty());
        assert!(registry.apply_event(&catalog(2, "current")));
        assert!(!registry.apply_event(&catalog(1, "old")));
        let source = registry.source(&id).unwrap();
        assert_eq!(source.status, SourceStatus::Ready);
        assert_eq!(source.catalog.metric_keys[0].as_str(), "current");
    }

    #[test]
    fn catalog_refreshes_retain_runs_loaded_for_other_projects() {
        let timestamp = "2026-01-01T00:00:00Z"
            .parse()
            .expect("fixed timestamp should parse");
        let projects = ["project-a", "project-b"]
            .map(|id| Project {
                project_id: ProjectId::from_string(id),
                name: id.to_owned(),
                created_at: timestamp,
            })
            .to_vec();
        let mut retained = CatalogSnapshot {
            projects: projects.clone(),
            runs: Vec::new(),
            metric_keys: Vec::new(),
        };
        for project in &projects {
            merge_catalog(
                &mut retained,
                &CatalogSnapshot {
                    projects: projects.clone(),
                    runs: vec![Run {
                        run_id: RunId::from_string(format!("run-{}", project.project_id.as_str())),
                        project_id: project.project_id.clone(),
                        name: "Run".to_owned(),
                        status: RunStatus::Finished,
                        created_at: timestamp,
                        started_at: timestamp,
                        finished_at: Some(timestamp),
                    }],
                    metric_keys: Vec::new(),
                },
                Some(&project.project_id),
            );
        }

        assert_eq!(retained.runs.len(), 2);
        assert!(projects.iter().all(|project| {
            retained
                .runs
                .iter()
                .any(|run| run.project_id == project.project_id)
        }));

        let replacement = retained.runs[1].clone();
        merge_catalog(
            &mut retained,
            &CatalogSnapshot {
                projects,
                runs: vec![replacement.clone()],
                metric_keys: Vec::new(),
            },
            None,
        );
        assert_eq!(retained.runs, [replacement]);
    }

    #[test]
    fn removing_a_source_does_not_delete_native_data() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let marker = root.path().join("native-data");
        std::fs::write(&marker, "retained")?;
        let mut registry = SourceRegistry::default();
        let source_id = registry.configure(configured_source("source", root.path()));

        let removed = registry
            .remove(&source_id)
            .expect("configured Source should be removable");

        assert_eq!(removed.root_path, root.path());
        assert_eq!(std::fs::read_to_string(marker)?, "retained");
        assert!(registry.source(&source_id).is_none());
        Ok(())
    }
}
