//! Synthetic, marker-triggered and revision-aware intake of Azure DevOps-shaped
//! work-item events (Atlas 5.2, 5.4, 2.8).
//!
//! This module has no Azure DevOps client and needs no credentials: events are
//! plain in-memory fixtures handed over by a trusted adapter. It decides only
//! whether an event starts an investigation run. The triage marker selects
//! candidates; it grants no data access. Every [`InvestigationRequest`] still
//! holds clear trusted-zone data that must pass the gateway
//! ([`crate::TenantVaults::release`]) before any investigator sees it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::{ClearCase, TenantId};

/// One discussion comment as delivered by the source, in source order.
#[derive(Clone, PartialEq, Eq)]
pub struct Comment {
    pub id: u64,
    pub author: String,
    pub text: String,
}

/// A synthetic Azure DevOps-shaped work-item event. Raw trusted-zone data:
/// intentionally has no `Debug` implementation.
#[derive(Clone, Default)]
pub struct WorkItemEvent {
    pub project: String,
    pub work_item_id: String,
    /// Source revision; strictly increases with each change of the work item.
    pub revision: u64,
    /// Identity that produced this revision.
    pub changed_by: String,
    pub title: String,
    pub description: String,
    /// Discussion in source order; the order is preserved, never re-sorted.
    pub comments: Vec<Comment>,
    /// Source/evidence references (links, attachments, related items) in source order.
    pub source_refs: Vec<String>,
    /// Remaining work-item fields, including marker and tenant fields.
    pub fields: BTreeMap<String, String>,
}

/// Trusted intake configuration (project profile). Defined by the trusted side.
pub struct IntakeConfig {
    marker_field: String,
    marker_value: String,
    tenant_field: String,
    investigator_identity: String,
    material_fields: BTreeSet<String>,
    projects: BTreeMap<String, BTreeSet<TenantId>>,
}

impl IntakeConfig {
    /// `marker_field` holds a `;`-separated tag list (like `System.Tags`) or a single
    /// value; the item is marked when one entry equals `marker_value`
    /// (ASCII case-insensitive, as Azure DevOps tags are). `tenant_field` holds the
    /// item's tenant claim(s). Comments and revisions authored by
    /// `investigator_identity` never trigger a run.
    pub fn new(
        marker_field: &str,
        marker_value: &str,
        tenant_field: &str,
        investigator_identity: &str,
    ) -> Self {
        Self {
            marker_field: marker_field.to_owned(),
            marker_value: marker_value.trim().to_owned(),
            tenant_field: tenant_field.to_owned(),
            investigator_identity: investigator_identity.to_owned(),
            material_fields: BTreeSet::new(),
            projects: BTreeMap::new(),
        }
    }

    /// Authorizes a project and the tenants whose work items it may contain.
    pub fn authorize_project(&mut self, project: &str, tenants: &[TenantId]) {
        self.projects
            .entry(project.to_owned())
            .or_default()
            .extend(tenants.iter().cloned());
    }

    /// Besides title, description, discussion and source references, changes to
    /// these fields count as material and trigger reinvestigation.
    pub fn material_field(&mut self, field: &str) {
        self.material_fields.insert(field.to_owned());
    }

    fn is_marked(&self, event: &WorkItemEvent) -> bool {
        !self.marker_value.is_empty()
            && event.fields.get(&self.marker_field).is_some_and(|value| {
                value
                    .split(';')
                    .any(|tag| tag.trim().eq_ignore_ascii_case(&self.marker_value))
            })
    }

    fn resolve_tenant(
        &self,
        authorized: &BTreeSet<TenantId>,
        event: &WorkItemEvent,
    ) -> Result<TenantId, SkipReason> {
        let claims: BTreeSet<TenantId> = event
            .fields
            .get(&self.tenant_field)
            .map(|value| {
                value
                    .split(';')
                    .filter_map(|claim| TenantId::new(claim).ok())
                    .collect()
            })
            .unwrap_or_default();

        if claims.len() > 1 {
            return Err(SkipReason::AmbiguousTenant);
        }
        if let Some(claim) = claims.into_iter().next() {
            return if authorized.contains(&claim) {
                Ok(claim)
            } else {
                Err(SkipReason::CrossTenant)
            };
        }
        // No claim on the item: only a single-tenant project resolves unambiguously.
        match authorized.iter().collect::<Vec<_>>().as_slice() {
            [only] => Ok((*only).clone()),
            [] => Err(SkipReason::UnresolvedTenant),
            _ => Err(SkipReason::AmbiguousTenant),
        }
    }

    fn relevant_content(&self, event: &WorkItemEvent) -> RelevantContent {
        RelevantContent {
            title: event.title.clone(),
            description: event.description.clone(),
            comments: event
                .comments
                .iter()
                .filter(|comment| comment.author != self.investigator_identity)
                .cloned()
                .collect(),
            source_refs: event.source_refs.clone(),
            material_fields: event
                .fields
                .iter()
                .filter(|(name, _)| self.material_fields.contains(*name))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
        }
    }
}

/// The content whose change warrants reinvestigation. Excludes the marker,
/// the tenant field, non-material fields and investigator-authored comments.
#[derive(Clone, PartialEq, Eq)]
struct RelevantContent {
    title: String,
    description: String,
    comments: Vec<Comment>,
    source_refs: Vec<String>,
    material_fields: BTreeMap<String, String>,
}

/// Why an event started no run. Carries no caller-supplied text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// Missing work-item id or duplicate comment ids.
    Malformed,
    /// Project is not authorized for intake.
    OutOfScope,
    /// Revision produced by the investigator itself.
    SelfGenerated,
    /// Same revision delivered again.
    Duplicate,
    /// Same revision delivered again with different content.
    RevisionConflict,
    /// Older revision than one already processed.
    OutOfOrder,
    /// Triage marker absent (never added, or removed).
    Unmarked,
    UnresolvedTenant,
    AmbiguousTenant,
    /// The item claims a tenant the project is not authorized for.
    CrossTenant,
    /// Newer revision without relevant change since the last run.
    NoRelevantChange,
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "malformed event",
            Self::OutOfScope => "project not authorized",
            Self::SelfGenerated => "investigator-generated revision",
            Self::Duplicate => "duplicate revision",
            Self::RevisionConflict => "conflicting content for a processed revision",
            Self::OutOfOrder => "out-of-order revision",
            Self::Unmarked => "work item not marked for triage",
            Self::UnresolvedTenant => "unresolved tenant",
            Self::AmbiguousTenant => "ambiguous tenant",
            Self::CrossTenant => "tenant not authorized for project",
            Self::NoRelevantChange => "no relevant change",
        })
    }
}

/// Whether a run is the first for the work item or a revision-aware rerun.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Initial,
    /// Supersedes the run at `previous_revision`; drafts tied to it are stale.
    Reinvestigation {
        previous_revision: u64,
    },
}

/// A started investigation run, bound to one source revision. Holds clear
/// trusted-zone data; its `Debug` output prints no case content.
pub struct InvestigationRequest {
    pub tenant: TenantId,
    pub project: String,
    pub work_item_id: String,
    pub revision: u64,
    /// 1-based run number for this work item.
    pub run: u64,
    pub trigger: Trigger,
    content: RelevantContent,
    /// Investigator-authored comments left out of the investigation input.
    pub excluded_investigator_comments: usize,
}

impl fmt::Debug for InvestigationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvestigationRequest")
            .field("tenant", &self.tenant)
            .field("project", &self.project)
            .field("work_item_id", &self.work_item_id)
            .field("revision", &self.revision)
            .field("run", &self.run)
            .field("trigger", &self.trigger)
            .finish_non_exhaustive()
    }
}

impl InvestigationRequest {
    pub fn title(&self) -> &str {
        &self.content.title
    }

    pub fn description(&self) -> &str {
        &self.content.description
    }

    /// Human discussion in source order (investigator comments excluded).
    pub fn discussion(&self) -> &[Comment] {
        &self.content.comments
    }

    pub fn source_refs(&self) -> &[String] {
        &self.content.source_refs
    }

    /// The trusted-zone case to hand to the gateway. Field names keep source
    /// order sortable: `title`, `description`, `comment.0001.author`,
    /// `comment.0001.text`, …, `source_ref.0001`, …, `field.<name>`. The marker
    /// and tenant fields are not included, so the marker cannot carry data.
    pub fn clear_case(&self) -> ClearCase {
        let mut case = ClearCase::new();
        case.add_field("title", &self.content.title);
        case.add_field("description", &self.content.description);
        for (index, comment) in self.content.comments.iter().enumerate() {
            let n = index + 1;
            case.add_field(&format!("comment.{n:04}.author"), &comment.author);
            case.add_field(&format!("comment.{n:04}.text"), &comment.text);
        }
        for (index, source_ref) in self.content.source_refs.iter().enumerate() {
            case.add_field(&format!("source_ref.{:04}", index + 1), source_ref);
        }
        for (name, value) in &self.content.material_fields {
            case.add_field(&format!("field.{name}"), value);
        }
        case
    }
}

/// Outcome of handling one event.
#[derive(Debug)]
pub enum IntakeOutcome {
    Investigate(Box<InvestigationRequest>),
    Skipped(SkipReason),
}

struct ItemState {
    last_revision: u64,
    last_content: RelevantContent,
    last_run: Option<(u64, u64, RelevantContent)>, // (run number, revision, content)
}

/// Trusted, in-memory intake ledger. Persistence is out of scope.
#[derive(Default)]
pub struct IntakeLedger {
    items: BTreeMap<(String, String), ItemState>,
}

impl fmt::Debug for IntakeLedger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntakeLedger")
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

impl IntakeLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decides whether `event` starts an investigation run and records it.
    pub fn handle(&mut self, config: &IntakeConfig, event: &WorkItemEvent) -> IntakeOutcome {
        match self.decide(config, event) {
            Ok(request) => IntakeOutcome::Investigate(Box::new(request)),
            Err(reason) => IntakeOutcome::Skipped(reason),
        }
    }

    fn decide(
        &mut self,
        config: &IntakeConfig,
        event: &WorkItemEvent,
    ) -> Result<InvestigationRequest, SkipReason> {
        let mut comment_ids = BTreeSet::new();
        if event.work_item_id.trim().is_empty()
            || !event.comments.iter().all(|c| comment_ids.insert(c.id))
        {
            return Err(SkipReason::Malformed);
        }
        let authorized = config
            .projects
            .get(&event.project)
            .ok_or(SkipReason::OutOfScope)?;

        let key = (event.project.clone(), event.work_item_id.clone());
        let content = config.relevant_content(event);

        // Revision ordering applies to every event, so a replayed or late
        // delivery can never re-trigger work, whatever its marker state.
        if let Some(state) = self.items.get(&key) {
            if event.revision < state.last_revision {
                return Err(SkipReason::OutOfOrder);
            }
            if event.revision == state.last_revision {
                return Err(if state.last_content == content {
                    SkipReason::Duplicate
                } else {
                    SkipReason::RevisionConflict
                });
            }
        }
        let state = self.items.entry(key).or_insert_with(|| ItemState {
            last_revision: event.revision,
            last_content: content.clone(),
            last_run: None,
        });
        state.last_revision = event.revision;
        state.last_content = content.clone();

        if event.changed_by == config.investigator_identity {
            return Err(SkipReason::SelfGenerated);
        }
        if !config.is_marked(event) {
            return Err(SkipReason::Unmarked);
        }
        let tenant = config.resolve_tenant(authorized, event)?;

        let (run, trigger) = match &state.last_run {
            Some((_, _, previous)) if *previous == content => {
                return Err(SkipReason::NoRelevantChange);
            }
            Some((run, previous_revision, _)) => (
                run + 1,
                Trigger::Reinvestigation {
                    previous_revision: *previous_revision,
                },
            ),
            None => (1, Trigger::Initial),
        };
        state.last_run = Some((run, event.revision, content.clone()));

        Ok(InvestigationRequest {
            tenant,
            project: event.project.clone(),
            work_item_id: event.work_item_id.clone(),
            revision: event.revision,
            run,
            trigger,
            excluded_investigator_comments: event.comments.len() - content.comments.len(),
            content,
        })
    }
}
