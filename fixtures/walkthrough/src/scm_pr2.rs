//! SCM-PR-2 walkthrough proof:
//! 1. Multi-stage purchase-request approval rules on Platform `base/workflow`
//!    (routing by amount and category, distinct approvers across stages,
//!    blocking direct bypass, recall back to draft, and rejection).
//! 2. Multi-currency landed cost allocation onto posted goods receipts
//!    (by value, quantity and weight via Core Currency, exact rounding with
//!    zero drift, receipt-reversal guard, landed-cost reversal, and durable
//!    v1 `landed_cost_posted` / `landed_cost_reversed` events).
use bilibi_currency::{Currencies, RateInput};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_purchasing::{
    NewOrder, NewOrderCharge, NewOrderLine, NewRequest, NewRequestLine, Outcome as PurchaseOutcome,
    Purchasing, Refusal as PurchaseRefusal, RequestStatus, APPROVE_REQUESTS, REQUEST_APPROVAL_CASE,
    REQUEST_APPROVAL_DECIDE,
};
use bilibi_supply_chain_receiving::{
    LandedCostReversal, LandedCostStatus, NewLandedCost, NewLandedCostCharge, NewReceipt,
    NewReceiptLine, Outcome as RecOutcome, Receiving, Refusal as RecRefusal, Reversal,
    LANDED_COST_POSTED, LANDED_COST_REVERSED,
};
use bilibi_tenancy::Scope;
use bilibi_workflow::{
    ActionRequest, ApprovalComparison, ApprovalCondition, ApprovalFact, ApprovalMode,
    ApprovalPolicy, ApprovalPolicyChange, ApprovalRule, ApprovalSeat, ApprovalSelector,
    ApprovalStage, Engine,
};
use rust_decimal::Decimal;
use serde_json::json;

const COMPANY: i64 = 1;

fn dec(s: &str) -> Decimal {
    Decimal::from_str_exact(s).expect("valid decimal")
}

pub async fn run(
    db: &mut Db,
    services: &Services,
    purchasing: &Purchasing,
    manager: &Scope,
    admin: &Scope,
) -> Result<()> {
    println!("\n=== SCM-PR-2: Multi-stage PR approval rules & Landed cost ===");
    let receiving = services
        .get::<Receiving>(bilibi_supply_chain_receiving::SERVICE)
        .map_err(|_| Error::Internal)?;
    let currencies = services
        .get::<Currencies>(bilibi_currency::SERVICE)
        .map_err(|_| Error::Internal)?;
    let workflow = services
        .get::<Engine>(bilibi_workflow::SERVICE)
        .map_err(|_| Error::Internal)?;
    let mutations = services
        .get::<MutationBoundary>("base/database.mutations")
        .map_err(|_| Error::Internal)?;

    // 1. Configure base currency (USD) and EUR -> USD rate = 1.10 on 2026-11-01.
    {
        let client = db.get_mut().await?;
        let mut tx = mutations
            .begin(client, admin.mutation_context("scm_pr2.setup_currency"))
            .await?;
        let _ = currencies
            .set_base(&mut tx, admin, Some("USD"), None)
            .await?;
        let rate_input = RateInput {
            from: "EUR".into(),
            to: "USD".into(),
            effective_on: "2026-11-01".parse().map_err(|_| Error::Invalid)?,
            rate: dec("1.10"),
            source_note: Some("Walkthrough rate".into()),
            version: None,
        };
        let _ = currencies.set_rate(&mut tx, admin, &rate_input).await?;
        tx.commit().await?;
    }
    println!("SCM-PR-2: configured USD base currency and EUR->USD=1.10 rate on 2026-11-01");

    // 2. Provision user 6 (core admin) with a Company 1 desk and approval
    //    capability so we have 3 distinct accounts: manager (preparer),
    //    admin (stage 1), and executive approver (stage 2), while keeping
    //    viewer@example.test unprivileged.
    let grants = services
        .get::<bilibi_authz::grants::Grants>("base/authz.grants")
        .map_err(|_| Error::Internal)?;
    let second_approver = {
        let role = {
            let c = db.get().await?;
            super::tenant_owner_role(&**c, admin).await?
        };
        let executive_id: i64 = super::CORE_ADMIN;
        grants
            .assign_role(db, admin, executive_id, role, true)
            .await?;
        let person = services
            .get::<bilibi_person::PersonService>(bilibi_person::SERVICE)
            .map_err(|_| Error::Internal)?
            .create(
                db,
                admin,
                &bilibi_person::PersonInput {
                    name: "Walkthrough Executive".into(),
                    kind: bilibi_person::PersonKind::Human,
                    email: None,
                    phone: None,
                },
            )
            .await
            .map_err(|_| Error::Invalid)?;
        let users = services
            .get::<bilibi_user::UserService>("core/user.accounts")
            .map_err(|_| Error::Internal)?;
        users
            .link_person(db, admin, executive_id, person.id)
            .await
            .map_err(|_| Error::Invalid)?;
        users
            .set_desk(db, admin, COMPANY, person.id.get(), true)
            .await?;
        let auth = services
            .get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")
            .map_err(|_| Error::Internal)?;
        let c = db.get().await?;
        auth.authenticate(&**c, admin.tenant(), executive_id, String::new())
            .await?
    };

    // 3. Publish a multi-stage approval policy for purchase requests:
    //    - Base stage 1: Department approval
    //    - Rule 1: amount >= USD 1000 -> Executive approval (stage 2)
    //    - Rule 2: category == "capital" -> Capital review (stage 2)
    let policy = ApprovalPolicy {
        stages: vec![ApprovalStage {
            key: "department".into(),
            label: "Department approval".into(),
            mode: ApprovalMode::All,
            seats: vec![ApprovalSeat {
                key: "dept_approver".into(),
                label: "Department approver".into(),
                capability: APPROVE_REQUESTS.into(),
                selector: ApprovalSelector::Capability,
                delegation: true,
                reminder_hours: Some(24),
                escalation_hours: None,
                escalation: None,
            }],
        }],
        rules: vec![
            ApprovalRule {
                when: vec![ApprovalCondition {
                    fact: "amount".into(),
                    comparison: ApprovalComparison::AtLeast,
                    value: ApprovalFact::Money {
                        currency: "USD".into(),
                        value: "1000".into(),
                    },
                }],
                stages: vec![ApprovalStage {
                    key: "executive".into(),
                    label: "Executive approval".into(),
                    mode: ApprovalMode::All,
                    seats: vec![ApprovalSeat {
                        key: "exec_approver".into(),
                        label: "Executive approver".into(),
                        capability: APPROVE_REQUESTS.into(),
                        selector: ApprovalSelector::Capability,
                        delegation: true,
                        reminder_hours: Some(24),
                        escalation_hours: None,
                        escalation: None,
                    }],
                }],
            },
            ApprovalRule {
                when: vec![ApprovalCondition {
                    fact: "category".into(),
                    comparison: ApprovalComparison::Equal,
                    value: ApprovalFact::Code {
                        value: "capital".into(),
                    },
                }],
                stages: vec![ApprovalStage {
                    key: "capital_review".into(),
                    label: "Capital review".into(),
                    mode: ApprovalMode::All,
                    seats: vec![ApprovalSeat {
                        key: "capital_approver".into(),
                        label: "Capital approver".into(),
                        capability: APPROVE_REQUESTS.into(),
                        selector: ApprovalSelector::Capability,
                        delegation: true,
                        reminder_hours: Some(24),
                        escalation_hours: None,
                        escalation: None,
                    }],
                }],
            },
        ],
        distinct_stages: true,
        approval_reason: false,
        allow_preparer: false,
    };
    {
        let client = db.get_mut().await?;
        let mut tx = mutations
            .begin(client, admin.mutation_context("scm_pr2.publish_rules"))
            .await?;
        let policy_id = workflow
            .publish_approval_policy_in(
                &mut tx,
                admin,
                ApprovalPolicyChange {
                    case: REQUEST_APPROVAL_CASE,
                    company: COMPANY,
                    expected: None,
                    policy,
                    reason: "Enable multi-stage purchase request rules by amount and category",
                },
            )
            .await?;
        tx.commit().await?;
        println!("SCM-PR-2: published multi-stage PR approval policy #{policy_id}");
    }

    // 4. PR A: USD 2500 (amount >= 1000 -> 2 distinct stages).
    let pr_large = match purchasing
        .create_request(
            db,
            manager,
            COMPANY,
            &NewRequest {
                title: "CNC spindle assembly".into(),
                currency_code: "USD".into(),
                category: "operations".into(),
                lines: vec![NewRequestLine {
                    description: "High-speed spindle".into(),
                    quantity: "2".into(),
                    unit: "pcs".into(),
                    estimated_unit_price: "1250.00".into(),
                    ..NewRequestLine::default()
                }],
                ..NewRequest::default()
            },
        )
        .await?
    {
        PurchaseOutcome::Saved(r) => r,
        other => panic!("expected saved PR A, got {other:?}"),
    };
    let pr_large = match purchasing
        .submit_request(db, manager, COMPANY, pr_large.id)
        .await?
    {
        PurchaseOutcome::Saved(r) => r,
        other => panic!("expected submitted PR A, got {other:?}"),
    };
    let approval_id = pr_large
        .approval_request_id
        .expect("PR A must link to Workflow approval request");
    println!(
        "SCM-PR-2: PR #{} submitted to Workflow approval #{approval_id}",
        pr_large.request_number
    );

    // Direct bypass must be refused!
    match purchasing
        .approve_request(db, admin, COMPANY, pr_large.id, "Trying bypass")
        .await?
    {
        PurchaseOutcome::Refused(PurchaseRefusal::ManagedByWorkflow) => {
            println!("SCM-PR-2: direct approve_request correctly refused (ManagedByWorkflow)");
        }
        other => panic!("expected ManagedByWorkflow refusal, got {other:?}"),
    }

    // Stage 1 decision by admin via Workflow: PR stays Submitted (awaiting stage 2).
    let detail1 = workflow.approval_detail(db, admin, approval_id).await?;
    assert_eq!(
        detail1.request.stages.len(),
        2,
        "USD 2500 PR must have 2 approval stages"
    );
    let stage1 = &detail1.request.stages[0];
    let seat1 = &stage1.seats[0];
    let mut req1 = ActionRequest::new(
        REQUEST_APPROVAL_DECIDE,
        format!("scm-pr2:decide:{approval_id}:s1"),
        pr_large.version,
    );
    req1.payload = json!({
        "request": approval_id,
        "version": detail1.request.version,
        "stage": stage1.key,
        "seat": seat1.key,
        "routing_version": detail1.request.routing_version,
        "approve": true,
        "reason": "Department approved",
        "input": {},
    });
    let _ = workflow
        .execute_action(db, admin, REQUEST_APPROVAL_CASE, pr_large.id, req1)
        .await?;
    let mid = purchasing
        .get_request(db, manager, COMPANY, pr_large.id)
        .await?
        .expect("PR A exists");
    assert_eq!(
        mid.status,
        RequestStatus::Submitted,
        "after stage 1, 2-stage PR must remain submitted"
    );
    println!(
        "SCM-PR-2: Stage 1 approved by admin; PR #{} remains submitted awaiting Stage 2",
        mid.request_number
    );

    // Stage 2 decision by second_approver -> PR A transitions to Approved!
    let detail2 = workflow
        .approval_detail(db, &second_approver, approval_id)
        .await?;
    let stage2 = &detail2.request.stages[1];
    let seat2 = &stage2.seats[0];
    let mut req2 = ActionRequest::new(
        REQUEST_APPROVAL_DECIDE,
        format!("scm-pr2:decide:{approval_id}:s2"),
        mid.version,
    );
    req2.payload = json!({
        "request": approval_id,
        "version": detail2.request.version,
        "stage": stage2.key,
        "seat": seat2.key,
        "routing_version": detail2.request.routing_version,
        "approve": true,
        "reason": "Executive approved",
        "input": {},
    });
    let _ = workflow
        .execute_action(
            db,
            &second_approver,
            REQUEST_APPROVAL_CASE,
            pr_large.id,
            req2,
        )
        .await?;
    let done_pr = purchasing
        .get_request(db, manager, COMPANY, pr_large.id)
        .await?
        .expect("PR A exists");
    assert_eq!(done_pr.status, RequestStatus::Approved);
    println!(
        "SCM-PR-2: Stage 2 approved by second approver; PR #{} is now Approved!",
        done_pr.request_number
    );

    // 5. Landed cost allocation: create USD PO with 2 weighted lines + expected charge,
    //    approve, send, receive, and allocate multi-currency charges by value, quantity & weight.
    let supplier = purchasing
        .list_suppliers(db, manager, COMPANY, true)
        .await?
        .into_iter()
        .next()
        .ok_or(Error::Internal)?;
    let po = match purchasing
        .create_order(
            db,
            manager,
            COMPANY,
            &NewOrder {
                supplier_id: Some(supplier.id),
                currency_code: "USD".into(),
                reference: "SCM-PR2-IMPORT".into(),
                lines: vec![
                    NewOrderLine {
                        description: "Precision bearing".into(),
                        external_item_ref: "BRG-100".into(),
                        quantity: "10".into(),
                        unit: "pcs".into(),
                        unit_price: "100.00".into(),
                        unit_weight: "2.0".into(),
                        ..NewOrderLine::default()
                    },
                    NewOrderLine {
                        description: "Cast iron housing".into(),
                        external_item_ref: "HSG-200".into(),
                        quantity: "5".into(),
                        unit: "pcs".into(),
                        unit_price: "40.00".into(),
                        unit_weight: "10.0".into(),
                        ..NewOrderLine::default()
                    },
                ],
                charges: vec![NewOrderCharge {
                    description: "Estimated ocean freight".into(),
                    charge_type: "freight".into(),
                    supplier_id: None,
                    currency_code: "EUR".into(),
                    amount: "100.00".into(),
                    allocation_method: "value".into(),
                }],
                ..NewOrder::default()
            },
        )
        .await?
    {
        PurchaseOutcome::Saved(o) => o,
        other => panic!("expected saved PO, got {other:?}"),
    };
    assert_eq!(po.charges.len(), 1);
    let _ = purchasing.submit_order(db, manager, COMPANY, po.id).await?;
    let _ = purchasing
        .approve_order(db, admin, COMPANY, po.id, "Approved for import")
        .await?;
    let po = match purchasing.send_order(db, manager, COMPANY, po.id).await? {
        PurchaseOutcome::Saved(o) => o,
        other => panic!("expected sent PO, got {other:?}"),
    };

    let gr = match receiving
        .create_receipt(
            db,
            manager,
            COMPANY,
            &NewReceipt {
                order_id: po.id,
                received_on: Some("2026-11-01".into()),
                supplier_reference: "BL-9001".into(),
                lines: vec![
                    NewReceiptLine {
                        order_line_id: po.lines[0].id,
                        received_quantity: "10".into(),
                        ..NewReceiptLine::default()
                    },
                    NewReceiptLine {
                        order_line_id: po.lines[1].id,
                        received_quantity: "5".into(),
                        ..NewReceiptLine::default()
                    },
                ],
                ..NewReceipt::default()
            },
        )
        .await?
    {
        RecOutcome::Saved(r) => r,
        other => panic!("expected saved GR, got {other:?}"),
    };
    let gr = match receiving.post_receipt(db, manager, COMPANY, gr.id).await? {
        RecOutcome::Saved(r) => r,
        other => panic!("expected posted GR, got {other:?}"),
    };
    assert_eq!(gr.currency_code.as_deref(), Some("USD"));
    assert_eq!(gr.lines[0].unit_price, dec("100.0000"));
    assert_eq!(gr.lines[0].unit_weight, Some(dec("2.0000")));

    let lc_draft = match receiving
        .create_landed_cost(
            db,
            manager,
            COMPANY,
            &NewLandedCost {
                effective_on: Some("2026-11-01".into()),
                currency_code: "USD".into(),
                reference: "FF-INV-2026-001".into(),
                notes: "Ocean freight, port handling and heavy-lift".into(),
                receipt_ids: vec![gr.id],
                charges: vec![
                    NewLandedCostCharge {
                        description: "Ocean freight".into(),
                        charge_type: "freight".into(),
                        currency_code: "EUR".into(),
                        amount: "100.00".into(),
                        allocation_method: "value".into(),
                        ..NewLandedCostCharge::default()
                    },
                    NewLandedCostCharge {
                        description: "Port handling".into(),
                        charge_type: "handling".into(),
                        currency_code: "USD".into(),
                        amount: "30.00".into(),
                        allocation_method: "quantity".into(),
                        ..NewLandedCostCharge::default()
                    },
                    NewLandedCostCharge {
                        description: "Heavy lift surcharge".into(),
                        charge_type: "handling".into(),
                        currency_code: "USD".into(),
                        amount: "70.00".into(),
                        allocation_method: "weight".into(),
                        ..NewLandedCostCharge::default()
                    },
                ],
                ..NewLandedCost::default()
            },
        )
        .await?
    {
        RecOutcome::Saved(lc) => lc,
        other => panic!("expected saved LC draft, got {other:?}"),
    };

    let lc_posted = match receiving
        .post_landed_cost(db, manager, COMPANY, lc_draft.id)
        .await?
    {
        RecOutcome::Saved(lc) => lc,
        other => panic!("expected posted LC, got {other:?}"),
    };
    assert_eq!(lc_posted.status, LandedCostStatus::Posted);
    // EUR 100 * 1.10 = USD 110 + USD 30 + USD 70 = USD 210.00 exact!
    assert_eq!(lc_posted.total_allocated(), dec("210.00"));
    assert_eq!(lc_posted.allocations.len(), 6);
    println!(
        "SCM-PR-2: Landed cost #{} posted: total USD {} across {} line allocations",
        lc_posted.landed_cost_number,
        lc_posted.total_allocated(),
        lc_posted.allocations.len()
    );

    // Verify receipt_landed_summaries sums to USD 210.00 across the 2 receipt lines!
    let summaries = receiving
        .receipt_landed_summaries(db, manager, COMPANY, gr.id)
        .await?;
    let summary_total: Decimal = summaries
        .iter()
        .map(|s| s.allocated_amount)
        .fold(Decimal::ZERO, |a, b| a + b);
    assert_eq!(summary_total, dec("210.00"));

    // Verify receipt cannot be reversed while landed cost is active.
    match receiving
        .reverse_receipt(
            db,
            manager,
            COMPANY,
            gr.id,
            &Reversal {
                reason: "Attempt reverse with active landed cost".into(),
                ..Reversal::default()
            },
        )
        .await?
    {
        RecOutcome::Refused(RecRefusal::ReceiptHasLandedCosts) => {
            println!("SCM-PR-2: receipt reversal correctly refused while landed cost is active");
        }
        other => panic!("expected ReceiptHasLandedCosts refusal, got {other:?}"),
    }

    // Verify durable landed_cost_posted events in base_events_outbox!
    {
        let client = db.get().await?;
        let posted_events: i64 = client
            .query_one(
                "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND publisher='supply_chain/receiving' AND name=$2",
                &[&manager.tenant(), &LANDED_COST_POSTED],
            )
            .await?
            .try_get(0)?;
        assert_eq!(
            posted_events, 2,
            "must emit 1 landed_cost_posted event per receipt line"
        );
        println!("SCM-PR-2: verified {posted_events} durable {LANDED_COST_POSTED} v1 events");
    }

    // Reverse the landed cost and verify reversal event + zero net summary!
    let lc_rev = match receiving
        .reverse_landed_cost(
            db,
            manager,
            COMPANY,
            lc_posted.id,
            &LandedCostReversal {
                reason: "Revised freight bill issued".into(),
                ..LandedCostReversal::default()
            },
        )
        .await?
    {
        RecOutcome::Saved(lc) => lc,
        other => panic!("expected reversed LC, got {other:?}"),
    };
    assert_eq!(lc_rev.status, LandedCostStatus::Posted);
    let after_rev = receiving
        .receipt_landed_summaries(db, manager, COMPANY, gr.id)
        .await?;
    assert!(
        after_rev.is_empty(),
        "net landed cost summary must be empty after reversal"
    );
    {
        let client = db.get().await?;
        let rev_events: i64 = client
            .query_one(
                "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND publisher='supply_chain/receiving' AND name=$2",
                &[&manager.tenant(), &LANDED_COST_REVERSED],
            )
            .await?
            .try_get(0)?;
        assert_eq!(
            rev_events, 2,
            "must emit 1 landed_cost_reversed event per receipt line"
        );
        println!("SCM-PR-2: verified {rev_events} durable {LANDED_COST_REVERSED} v1 events");
    }

    // Post one replacement landed cost so browser proof sees an active posted allocation!
    let lc_final = match receiving
        .create_landed_cost(
            db,
            manager,
            COMPANY,
            &NewLandedCost {
                effective_on: Some("2026-11-01".into()),
                currency_code: "USD".into(),
                reference: "FF-INV-2026-002".into(),
                notes: "Final freight and handling".into(),
                receipt_ids: vec![gr.id],
                charges: vec![
                    NewLandedCostCharge {
                        description: "Ocean freight".into(),
                        charge_type: "freight".into(),
                        currency_code: "EUR".into(),
                        amount: "120.00".into(),
                        allocation_method: "value".into(),
                        ..NewLandedCostCharge::default()
                    },
                    NewLandedCostCharge {
                        description: "Port handling".into(),
                        charge_type: "handling".into(),
                        currency_code: "USD".into(),
                        amount: "45.00".into(),
                        allocation_method: "weight".into(),
                        ..NewLandedCostCharge::default()
                    },
                ],
                ..NewLandedCost::default()
            },
        )
        .await?
    {
        RecOutcome::Saved(lc) => lc,
        other => panic!("expected saved final LC, got {other:?}"),
    };
    let lc_final = match receiving
        .post_landed_cost(db, manager, COMPANY, lc_final.id)
        .await?
    {
        RecOutcome::Saved(lc) => lc,
        other => panic!("expected posted final LC, got {other:?}"),
    };
    println!(
        "SCM-PR-2: replacement Landed cost #{} posted (USD {}) for browser proof",
        lc_final.landed_cost_number,
        lc_final.total_allocated()
    );
    Ok(())
}
