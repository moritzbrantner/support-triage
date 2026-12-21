//! Synthetic demonstration of marker-triggered, revision-aware intake (Atlas 5.2,
//! 5.4, issue #5). Never use on real tickets: all values are invented fixtures and
//! there is no Azure DevOps client.

use std::collections::BTreeMap;

use support_triage::TenantId;
use support_triage::intake::{Comment, IntakeConfig, IntakeLedger, IntakeOutcome, WorkItemEvent};

fn main() {
    let mut config = IntakeConfig::new(
        "System.Tags",
        "auto-triage",
        "Custom.Tenant",
        "support-triage-bot",
    );
    config.authorize_project("Support", &[TenantId::new("tenant-a").expect("tenant")]);

    let base = WorkItemEvent {
        project: "Support".into(),
        work_item_id: "WI-101".into(),
        revision: 1,
        changed_by: "engineer@synthetic".into(),
        title: "Login fails".into(),
        description: "Synthetic description".into(),
        comments: vec![],
        source_refs: vec!["log://auth#L40".into()],
        fields: BTreeMap::from([("System.Tags".into(), "auto-triage".into())]),
    };
    let with = |revision: u64, edit: &dyn Fn(&mut WorkItemEvent)| {
        let mut event = base.clone();
        event.revision = revision;
        edit(&mut event);
        event
    };
    let comment = |id, author: &str| Comment {
        id,
        author: author.into(),
        text: format!("synthetic comment {id}"),
    };

    let steps = [
        ("marked rev 1", with(1, &|_| {})),
        ("replayed rev 1", with(1, &|_| {})),
        (
            "bot comment rev 2",
            with(2, &|e| {
                e.changed_by = "support-triage-bot".into();
                e.comments.push(comment(1, "support-triage-bot"));
            }),
        ),
        (
            "human comment rev 3",
            with(3, &|e| {
                e.comments.push(comment(1, "support-triage-bot"));
                e.comments.push(comment(2, "PERSON_1"));
            }),
        ),
        (
            "marker removed rev 4",
            with(4, &|e| {
                e.fields.insert("System.Tags".into(), String::new());
                e.comments.push(comment(3, "PERSON_1"));
            }),
        ),
        (
            "cross-tenant rev 5",
            with(5, &|e| {
                e.fields.insert("Custom.Tenant".into(), "tenant-b".into());
            }),
        ),
    ];

    let mut ledger = IntakeLedger::new();
    for (label, event) in &steps {
        match ledger.handle(&config, event) {
            IntakeOutcome::Investigate(request) => println!(
                "{label}: run={} revision={} trigger={:?}",
                request.run, request.revision, request.trigger
            ),
            IntakeOutcome::Skipped(reason) => println!("{label}: skipped ({reason})"),
        }
    }
    println!("Synthetic only: no Azure DevOps access; the marker grants no data access.");
}
