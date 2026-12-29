use super::{request_record, request_row, revision, Request, RequestLine, RequestStatus};
use std::time::UNIX_EPOCH;

#[test]
fn same_second_draft_edits_invalidate_the_open_revision() {
    let mut draft = Request {
        id: 1,
        request_number: 1,
        status: RequestStatus::Draft,
        title: "Bearings".into(),
        justification: None,
        needed_on: None,
        currency_code: None,
        minor_units: 2,
        category: None,
        version: 3,
        approval_request_id: None,
        created_by_user_id: 1,
        created_by_impersonator_id: None,
        submitted_by_user_id: None,
        submitted_at: None,
        decided_by_user_id: None,
        decided_at: None,
        decision_reason: None,
        custom_fields: Default::default(),
        inserted_at: UNIX_EPOCH,
        updated_at: UNIX_EPOCH,
        company_id: 1,
        lines: vec![RequestLine {
            id: 1,
            line_number: 1,
            description: "Bearing".into(),
            external_item_ref: None,
            quantity: 2.into(),
            unit: "pcs".into(),
            estimated_unit_price: None,
        }],
        events: vec![],
        files: vec![],
    };
    let opened = revision(&draft);
    assert_eq!(request_row(&draft)["revision"], opened);
    assert_eq!(request_record(draft.clone())["revision"], opened);

    draft.lines[0].quantity = 3.into();
    let corrected = revision(&draft);
    assert_ne!(corrected, opened);

    draft.title = "Revised bearings".into();
    assert_ne!(revision(&draft), corrected);
}
