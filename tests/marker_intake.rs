//! Acceptance for issue #5: marker-triggered, revision-aware intake of synthetic
//! Azure DevOps-shaped work items (Atlas 5.2, 5.4, 2.8). Synthetic fixtures only;
//! no Azure DevOps client or credentials exist in this crate.

use std::collections::BTreeMap;

use support_triage::intake::{
    Comment, IntakeConfig, IntakeLedger, IntakeOutcome, InvestigationRequest, SkipReason, Trigger,
    WorkItemEvent,
};
use support_triage::{FieldPolicy, GatewayError, TenantId, TenantVaults};

const BOT: &str = "support-triage-bot";
const TAGS: &str = "System.Tags";
const TENANT: &str = "Custom.Tenant";
const SECRET: &str = "Zelda Synthetic cannot sign in from 10.0.0.7";

fn tenant(id: &str) -> TenantId {
    TenantId::new(id).unwrap()
}

fn config() -> IntakeConfig {
    let mut config = IntakeConfig::new(TAGS, "auto-triage", TENANT, BOT);
    config.authorize_project("Support", &[tenant("tenant-a")]);
    config.authorize_project("Shared", &[tenant("tenant-a"), tenant("tenant-b")]);
    config.material_field("System.State");
    config
}

fn comment(id: u64, author: &str, text: &str) -> Comment {
    Comment {
        id,
        author: author.into(),
        text: text.into(),
    }
}

fn event(revision: u64) -> WorkItemEvent {
    let mut fields = BTreeMap::new();
    fields.insert(TAGS.into(), "customer; Auto-Triage".into());
    fields.insert("System.State".into(), "Active".into());
    WorkItemEvent {
        project: "Support".into(),
        work_item_id: "WI-101".into(),
        revision,
        changed_by: "engineer@synthetic".into(),
        title: "Login fails".into(),
        description: SECRET.into(),
        comments: vec![
            comment(7, "PERSON_A", "second in id order but first posted"),
            comment(3, "PERSON_B", "reply"),
        ],
        source_refs: vec!["log://auth/2026-10-15#L40".into(), "WI-77".into()],
        fields,
    }
}

fn run(outcome: IntakeOutcome) -> InvestigationRequest {
    match outcome {
        IntakeOutcome::Investigate(request) => *request,
        IntakeOutcome::Skipped(reason) => panic!("expected a run, got {reason:?}"),
    }
}

fn skipped(outcome: IntakeOutcome) -> SkipReason {
    match outcome {
        IntakeOutcome::Skipped(reason) => reason,
        IntakeOutcome::Investigate(request) => panic!("unexpected run {request:?}"),
    }
}

#[test]
fn marked_item_in_authorized_project_starts_one_run() {
    let mut ledger = IntakeLedger::new();
    let request = run(ledger.handle(&config(), &event(1)));
    assert_eq!(request.tenant, tenant("tenant-a"));
    assert_eq!(request.revision, 1);
    assert_eq!(request.run, 1);
    assert_eq!(request.trigger, Trigger::Initial);
}

#[test]
fn source_refs_and_comment_order_are_preserved() {
    let request = run(IntakeLedger::new().handle(&config(), &event(1)));
    let ids: Vec<u64> = request.discussion().iter().map(|c| c.id).collect();
    assert_eq!(ids, [7, 3]);
    assert_eq!(
        request.source_refs(),
        ["log://auth/2026-10-15#L40", "WI-77"]
    );
}

#[test]
fn unmarked_and_out_of_scope_items_start_no_run() {
    let mut unmarked = event(1);
    unmarked
        .fields
        .insert(TAGS.into(), "customer; auto-triage-later".into());
    assert_eq!(
        skipped(IntakeLedger::new().handle(&config(), &unmarked)),
        SkipReason::Unmarked
    );

    let mut no_field = event(1);
    no_field.fields.remove(TAGS);
    assert_eq!(
        skipped(IntakeLedger::new().handle(&config(), &no_field)),
        SkipReason::Unmarked
    );

    let mut foreign = event(1);
    foreign.project = "Unlisted".into();
    assert_eq!(
        skipped(IntakeLedger::new().handle(&config(), &foreign)),
        SkipReason::OutOfScope
    );
}

#[test]
fn ambiguous_and_cross_tenant_items_are_rejected() {
    let mut multi_claim = event(1);
    multi_claim
        .fields
        .insert(TENANT.into(), "tenant-a; tenant-b".into());
    assert_eq!(
        skipped(IntakeLedger::new().handle(&config(), &multi_claim)),
        SkipReason::AmbiguousTenant
    );

    let mut cross = event(1);
    cross.fields.insert(TENANT.into(), "tenant-b".into());
    assert_eq!(
        skipped(IntakeLedger::new().handle(&config(), &cross)),
        SkipReason::CrossTenant
    );

    let mut shared_unclaimed = event(1);
    shared_unclaimed.project = "Shared".into();
    assert_eq!(
        skipped(IntakeLedger::new().handle(&config(), &shared_unclaimed)),
        SkipReason::AmbiguousTenant
    );

    let mut shared_claimed = shared_unclaimed.clone();
    shared_claimed
        .fields
        .insert(TENANT.into(), " tenant-b ".into());
    let request = run(IntakeLedger::new().handle(&config(), &shared_claimed));
    assert_eq!(request.tenant, tenant("tenant-b"));
}

#[test]
fn replayed_and_reordered_events_start_no_duplicate_run() {
    let config = config();
    let mut ledger = IntakeLedger::new();
    run(ledger.handle(&config, &event(1)));
    assert_eq!(
        skipped(ledger.handle(&config, &event(1))),
        SkipReason::Duplicate
    );

    let mut rev3 = event(3);
    rev3.comments.push(comment(9, "PERSON_A", "still failing"));
    assert_eq!(run(ledger.handle(&config, &rev3)).run, 2);

    let mut late_rev2 = event(2);
    late_rev2
        .comments
        .push(comment(8, "PERSON_A", "late delivery"));
    assert_eq!(
        skipped(ledger.handle(&config, &late_rev2)),
        SkipReason::OutOfOrder
    );

    let mut tampered_rev3 = rev3.clone();
    tampered_rev3.title = "different".into();
    assert_eq!(
        skipped(ledger.handle(&config, &tampered_rev3)),
        SkipReason::RevisionConflict
    );
}

#[test]
fn relevant_change_triggers_revision_aware_reinvestigation() {
    let config = config();
    let mut ledger = IntakeLedger::new();
    run(ledger.handle(&config, &event(1)));

    let mut rev2 = event(2);
    rev2.comments.push(comment(11, "PERSON_C", "new detail"));
    let request = run(ledger.handle(&config, &rev2));
    assert_eq!(request.revision, 2);
    assert_eq!(request.run, 2);
    assert_eq!(
        request.trigger,
        Trigger::Reinvestigation {
            previous_revision: 1
        }
    );
    assert_eq!(request.discussion().last().unwrap().text, "new detail");

    let mut rev3 = rev2.clone();
    rev3.revision = 3;
    rev3.fields.insert("System.State".into(), "Resolved".into());
    assert_eq!(run(ledger.handle(&config, &rev3)).run, 3);
}

#[test]
fn irrelevant_changes_start_no_run() {
    let config = config();
    let mut ledger = IntakeLedger::new();
    run(ledger.handle(&config, &event(1)));

    let mut rev2 = event(2);
    rev2.fields
        .insert("System.AssignedTo".into(), "PERSON_Z".into());
    rev2.fields
        .insert(TAGS.into(), "auto-triage; customer; urgent".into());
    assert_eq!(
        skipped(ledger.handle(&config, &rev2)),
        SkipReason::NoRelevantChange
    );
}

#[test]
fn removing_the_marker_stops_automatic_runs() {
    let config = config();
    let mut ledger = IntakeLedger::new();
    run(ledger.handle(&config, &event(1)));

    let mut rev2 = event(2);
    rev2.fields.insert(TAGS.into(), "customer".into());
    rev2.comments
        .push(comment(12, "PERSON_C", "relevant but unmarked"));
    assert_eq!(skipped(ledger.handle(&config, &rev2)), SkipReason::Unmarked);

    let mut rev3 = rev2.clone();
    rev3.revision = 3;
    rev3.comments.push(comment(13, "PERSON_C", "another one"));
    assert_eq!(skipped(ledger.handle(&config, &rev3)), SkipReason::Unmarked);

    // Re-marking resumes runs because content changed since the last run.
    let mut rev4 = rev3.clone();
    rev4.revision = 4;
    rev4.fields.insert(TAGS.into(), "auto-triage".into());
    let request = run(ledger.handle(&config, &rev4));
    assert_eq!(
        request.trigger,
        Trigger::Reinvestigation {
            previous_revision: 1
        }
    );
}

#[test]
fn investigator_output_cannot_trigger_itself() {
    let config = config();
    let mut ledger = IntakeLedger::new();
    run(ledger.handle(&config, &event(1)));

    let mut bot_rev = event(2);
    bot_rev.changed_by = BOT.into();
    bot_rev.comments.push(comment(20, BOT, "draft assessment"));
    assert_eq!(
        skipped(ledger.handle(&config, &bot_rev)),
        SkipReason::SelfGenerated
    );

    // A later unrelated human revision still carries the bot comment: no run.
    let mut human = bot_rev.clone();
    human.revision = 3;
    human.changed_by = "engineer@synthetic".into();
    assert_eq!(
        skipped(ledger.handle(&config, &human)),
        SkipReason::NoRelevantChange
    );

    // A relevant human change reruns without feeding the bot comment back.
    human.revision = 4;
    human.comments.push(comment(21, "PERSON_A", "tried that"));
    let request = run(ledger.handle(&config, &human));
    assert_eq!(request.excluded_investigator_comments, 1);
    assert!(request.discussion().iter().all(|c| c.author != BOT));
}

#[test]
fn marker_grants_no_data_access_or_privacy_exception() {
    let request = run(IntakeLedger::new().handle(&config(), &event(1)));

    let mut vaults = TenantVaults::new();
    vaults.register(&request.tenant).unwrap();

    // Nothing approved: the marked case releases nothing.
    let bundle = vaults
        .release(&request.tenant, &FieldPolicy::new(), &request.clear_case())
        .unwrap();
    assert!(bundle.fields.is_empty());

    // The marker and tenant fields never become case data.
    let mut policy = FieldPolicy::new();
    policy.allow_exact("field.System.Tags", &["customer; Auto-Triage"]);
    policy.allow_exact("title", &["Login fails"]);
    let bundle = vaults
        .release(&request.tenant, &policy, &request.clear_case())
        .unwrap();
    assert_eq!(bundle.fields.keys().collect::<Vec<_>>(), ["title"]);

    // Unapproved free text still fails closed.
    policy.allow_exact("description", &["something else"]);
    assert_eq!(
        vaults.release(&request.tenant, &policy, &request.clear_case()),
        Err(GatewayError::UnapprovedValue)
    );

    // An unregistered tenant cannot be released through, marker or not.
    assert_eq!(
        vaults.release(&tenant("tenant-b"), &policy, &request.clear_case()),
        Err(GatewayError::UnresolvedTenant)
    );
}

#[test]
fn diagnostics_do_not_leak_case_content() {
    let mut ledger = IntakeLedger::new();
    let request = run(ledger.handle(&config(), &event(1)));
    assert!(!format!("{request:?}").contains("Zelda"));
    assert!(!format!("{ledger:?}").contains("Zelda"));

    let mut cross = event(1);
    cross.fields.insert(TENANT.into(), SECRET.into());
    let reason = skipped(IntakeLedger::new().handle(&config(), &cross));
    assert_eq!(reason, SkipReason::CrossTenant);
    assert!(!reason.to_string().contains("Zelda"));
    assert!(!format!("{reason:?}").contains("Zelda"));
}

#[test]
fn malformed_events_are_rejected() {
    let mut no_id = event(1);
    no_id.work_item_id = "  ".into();
    assert_eq!(
        skipped(IntakeLedger::new().handle(&config(), &no_id)),
        SkipReason::Malformed
    );

    let mut dup_comment = event(1);
    dup_comment.comments.push(comment(7, "PERSON_C", "dup id"));
    assert_eq!(
        skipped(IntakeLedger::new().handle(&config(), &dup_comment)),
        SkipReason::Malformed
    );
}
