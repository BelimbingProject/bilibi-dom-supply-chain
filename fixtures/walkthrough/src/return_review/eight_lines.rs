//! The return form lists every received line of an order, however many, and
//! saves exactly the lines the buyer filled in. Proof only: the form is the
//! one on main, with no line editor.
use super::{
    check, saved, vote, Db, Decimal, Error, HashMap, NewOrder, Purchasing, ReceiptLine, Result,
    ReturnStatus, Scope, Services, SERVICE,
};
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use serde_json::{json, Map, Value};

const LINES: usize = 8;
const QUANTITY: i64 = 10;

fn field(id: i64) -> String {
    format!("return[quantity][{id}]")
}

async fn mounted(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    order: i64,
) -> Result<Box<dyn LiveState<Scope, Error>>> {
    pages
        .0
        .mount(PageRequest {
            db,
            operation: "returns",
            scope: Some(scope),
            path: &HashMap::new(),
            query: &HashMap::from([("order".into(), order.to_string())]),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)
}

async fn send(
    db: &mut Db,
    live: &mut dyn LiveState<Scope, Error>,
    scope: &Scope,
    credential: &str,
    input: LiveInput<'_>,
) -> Result<LiveBody> {
    live.update(LiveRequest {
        db,
        scope,
        credential,
        input,
    })
    .await
}

fn payload(kind: &str, company: i64, number: i64, quantities: &[(i64, &str)]) -> Value {
    let mut body = Map::new();
    body.insert("type".into(), json!(kind));
    body.insert("return[company_id]".into(), json!(company.to_string()));
    body.insert("return[order_number]".into(), json!(number.to_string()));
    body.insert("return[reason]".into(), json!("Wrong size"));
    for (id, quantity) in quantities {
        body.insert(field(*id), json!(quantity));
    }
    Value::Object(body)
}

async fn received(
    p: &Purchasing,
    db: &mut Db,
    scope: &Scope,
    company: i64,
    order: i64,
) -> Result<Vec<Decimal>> {
    Ok(p.get_order(db, scope, company, order)
        .await?
        .ok_or(Error::NotFound)?
        .lines
        .iter()
        .map(|line| line.received_quantity)
        .collect())
}

/// `approver` is `Some` while a purchase return rule is published: saving the
/// draft leaves quantities unchanged, submitting waits in Workflow without
/// deducting yet, and approving deducts each line once.
#[allow(clippy::too_many_arguments)]
pub(super) async fn check_eight(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    credential: &str,
    company: i64,
    other_company: i64,
    supplier: i64,
    approver: Option<&Scope>,
) -> Result<()> {
    let p = services.get::<Purchasing>(SERVICE)?;
    let pages = services.get::<PageService<Scope, Error>>("supply_chain/purchasing.pages")?;
    let units = ["pcs", "box"];
    let order = saved(
        p.create_order(
            db,
            scope,
            company,
            &NewOrder {
                supplier_id: Some(supplier),
                currency_code: "MYR".into(),
                lines: (1..=LINES)
                    .map(|n| {
                        crate::order_line(
                            &format!("Return item {n}"),
                            &QUANTITY.to_string(),
                            units[n % 2],
                            "3",
                            None,
                        )
                    })
                    .collect(),
                ..NewOrder::default()
            },
        )
        .await?,
        "draft eight-line order",
    )?;
    saved(
        p.submit_order(db, scope, company, order.id).await?,
        "confirm eight-line order",
    )?;
    let sent = saved(
        p.send_order(db, scope, company, order.id).await?,
        "send eight-line order",
    )?;
    let ids: Vec<i64> = sent.lines.iter().map(|line| line.id).collect();
    let all: Vec<ReceiptLine> = ids
        .iter()
        .map(|&line_id| ReceiptLine {
            line_id,
            quantity: Decimal::from(QUANTITY),
        })
        .collect();
    saved(
        p.record_receipt(db, scope, company, sent.id, &all, Decimal::ZERO)
            .await?,
        "receive all eight lines",
    )?;
    check(ids.len() == LINES, "the order has eight lines")?;

    // Desktop and phone render the same form: eight received lines with
    // number, description, quantity and unit.
    let mut live = mounted(db, &pages, scope, sent.id).await?;
    let open = send(db, live.as_mut(), scope, credential, LiveInput::Refresh).await?;
    let all_listed = ids.iter().enumerate().all(|(index, id)| {
        let n = index + 1;
        open.html.contains(&format!("return_quantity_{id}"))
            && open.html.contains(&format!("{n}. Return item {n}"))
            && open
                .html
                .contains(&format!("Received {QUANTITY} {}", units[n % 2]))
    });
    check(all_listed, "all eight received lines are listed")?;

    // Fill lines 1, 6 and 8 and leave the rest blank.
    let wanted = [(ids[0], "3"), (ids[5], "2"), (ids[7], "1")];
    let mut typed: Vec<(i64, &str)> = ids.iter().map(|&id| (id, "")).collect();
    for (id, quantity) in wanted {
        typed.iter_mut().find(|(line, _)| *line == id).unwrap().1 = quantity;
    }
    let form = payload("return_form", company, sent.order_number, &typed);
    send(
        db,
        live.as_mut(),
        scope,
        credential,
        LiveInput::Event(&form),
    )
    .await?;
    let save = payload("save_return", company, sent.order_number, &typed);
    let first = send(
        db,
        live.as_mut(),
        scope,
        credential,
        LiveInput::Event(&save),
    )
    .await?;
    let first_id: i64 = first
        .redirect
        .as_deref()
        .and_then(|path| path.rsplit('/').next())
        .and_then(|id| id.parse().ok())
        .ok_or(Error::Internal)?;
    let draft = p
        .get_return(db, scope, company, first_id)
        .await?
        .ok_or(Error::NotFound)?;
    let mut saved_lines: Vec<_> = draft
        .lines
        .iter()
        .map(|line| (line.order_line_id, line.quantity))
        .collect();
    saved_lines.sort_unstable();
    let mut expected = vec![
        (ids[0], Decimal::from(3)),
        (ids[5], Decimal::from(2)),
        (ids[7], Decimal::ONE),
    ];
    expected.sort_unstable();
    check(
        saved_lines == expected,
        "blanks are skipped and the draft holds exactly lines 1, 6 and 8",
    )?;
    let expect_first: Vec<Decimal> = (0..LINES)
        .map(|index| {
            Decimal::from(QUANTITY)
                - match index {
                    0 => Decimal::from(3),
                    5 => Decimal::from(2),
                    7 => Decimal::ONE,
                    _ => Decimal::ZERO,
                }
        })
        .collect();
    let expect_first_sum = Decimal::from(LINES as i64 * QUANTITY - 3 - 2 - 1);
    if let Some(approver) = approver {
        check(
            received(&p, db, scope, company, sent.id)
                .await?
                .iter()
                .all(|q| *q == Decimal::from(QUANTITY)),
            "a draft under a published rule leaves every received quantity as it was",
        )?;
        let pending = saved(
            p.submit_return(db, scope, company, first_id).await?,
            "submit the three-line return for approval",
        )?;
        check(
            pending.status == ReturnStatus::Submitted
                && pending.approval_pending
                && pending.approval_request_id.is_some()
                && received(&p, db, scope, company, sent.id)
                    .await?
                    .iter()
                    .all(|q| *q == Decimal::from(QUANTITY)),
            "a pending ruled return waits in Workflow without deducting received quantities",
        )?;
        let posted = vote(
            db,
            services,
            approver,
            company,
            first_id,
            true,
            "Approve three-line return",
        )
        .await?;
        let after: Vec<Decimal> = received(&p, db, scope, company, sent.id).await?;
        check(
            posted.status == ReturnStatus::Posted
                && !posted.approval_pending
                && posted.approval_request_id.is_some()
                && posted.posted_by_user_id == Some(approver.user())
                && after == expect_first
                && after.iter().copied().sum::<Decimal>() == expect_first_sum,
            "approving the ruled three-line return deducts lines 1, 6 and 8 once",
        )?;
        return Ok(());
    }
    saved(
        p.submit_return(db, scope, company, first_id).await?,
        "post the three-line return",
    )?;
    let after: Vec<Decimal> = received(&p, db, scope, company, sent.id).await?;
    check(
        after == expect_first && after.iter().copied().sum::<Decimal>() == expect_first_sum,
        "the return takes off exactly its three lines, once",
    )?;

    // Reopen: the form shows what is left and a second return of all eight
    // takes one more from each line, never the first return again.
    let mut reopened = mounted(db, &pages, scope, sent.id).await?;
    let again = send(db, reopened.as_mut(), scope, credential, LiveInput::Refresh).await?;
    check(
        again
            .html
            .contains(&format!("Received {} {}", QUANTITY - 3, units[1]))
            && ids
                .iter()
                .all(|id| again.html.contains(&format!("return_quantity_{id}"))),
        "reopened, the form shows the quantities still received on all eight lines",
    )?;
    let every: Vec<(i64, &str)> = ids.iter().map(|&id| (id, "1")).collect();
    let form = payload("return_form", company, sent.order_number, &every);
    send(
        db,
        reopened.as_mut(),
        scope,
        credential,
        LiveInput::Event(&form),
    )
    .await?;
    let save = payload("save_return", company, sent.order_number, &every);
    let second = send(
        db,
        reopened.as_mut(),
        scope,
        credential,
        LiveInput::Event(&save),
    )
    .await?;
    let second_id: i64 = second
        .redirect
        .as_deref()
        .and_then(|path| path.rsplit('/').next())
        .and_then(|id| id.parse().ok())
        .ok_or(Error::Internal)?;
    saved(
        p.submit_return(db, scope, company, second_id).await?,
        "post the eight-line return",
    )?;
    let after: Vec<Decimal> = received(&p, db, scope, company, sent.id).await?;
    check(
        after
            .iter()
            .zip(&expect_first)
            .all(|(now, before)| *now == *before - Decimal::ONE)
            && after.iter().copied().sum::<Decimal>() == Decimal::from(LINES as i64 * QUANTITY - 3 - 2 - 1 - LINES as i64),
        "a return of all eight after a prior return takes off one more each and no second deduction",
    )?;

    // A receipt reversed between typing and saving refuses the whole return.
    let mut stale = mounted(db, &pages, scope, sent.id).await?;
    send(db, stale.as_mut(), scope, credential, LiveInput::Refresh).await?;
    let typed: Vec<(i64, &str)> = ids.iter().map(|&id| (id, "5")).collect();
    let form = payload("return_form", company, sent.order_number, &typed);
    send(
        db,
        stale.as_mut(),
        scope,
        credential,
        LiveInput::Event(&form),
    )
    .await?;
    saved(
        p.reverse_receipt(
            db,
            scope,
            company,
            sent.id,
            &[ReceiptLine {
                line_id: ids[2],
                quantity: Decimal::from(QUANTITY - 1),
            }],
            "Wrong delivery",
        )
        .await?,
        "reverse one line",
    )?;
    let save = payload("save_return", company, sent.order_number, &typed);
    let refused = send(
        db,
        stale.as_mut(),
        scope,
        credential,
        LiveInput::Event(&save),
    )
    .await?;
    let count: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM supply_chain_purchasing_returns WHERE company_id=$1 AND order_id=$2",
            &[&company, &sent.id],
        )
        .await?
        .get(0);
    check(
        refused.redirect.is_none() && count == 2,
        "a reversal in between refuses the save and nothing is saved",
    )?;

    // Switching company drops the order's lines and typed quantities.
    let switch = payload("return_form", other_company, sent.order_number, &typed);
    let switched = send(
        db,
        stale.as_mut(),
        scope,
        credential,
        LiveInput::Event(&switch),
    )
    .await?;
    check(
        !switched.html.contains("return_quantity_"),
        "switching company clears the lines of the first company's order",
    )?;
    Ok(())
}
