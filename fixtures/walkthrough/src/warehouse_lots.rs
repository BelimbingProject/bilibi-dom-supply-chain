//! Confirm, reserve and complete using the same live page events as the browser.
use super::{kept, stage_confirmed_sales_order, COMPANY};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_supply_chain_warehouse::{
    NewPickingList, NewPickingListLine, PackingList, PackingStatus, PickingList, PickingStatus,
    Warehouse, PACKING_COMPLETED,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;

type Page = Box<dyn LiveState<Scope, Error>>;

struct Forms<'a> {
    db: &'a mut Db,
    pages: &'a PageService<Scope, Error>,
    warehouse: &'a Warehouse,
    scope: &'a Scope,
    credential: &'a str,
}

impl Forms<'_> {
    async fn open(&mut self, operation: &'static str, id: i64) -> Result<Page> {
        let mut page = self
            .pages
            .0
            .mount(PageRequest {
                db: self.db,
                operation,
                scope: Some(self.scope),
                path: &HashMap::from([("id".to_owned(), id.to_string())]),
                query: &HashMap::new(),
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        page.update(LiveRequest {
            db: self.db,
            scope: self.scope,
            credential: self.credential,
            input: LiveInput::Refresh,
        })
        .await?;
        Ok(page)
    }

    async fn send(&mut self, page: &mut Page, event: Value) -> Result<LiveBody> {
        page.update(LiveRequest {
            db: self.db,
            scope: self.scope,
            credential: self.credential,
            input: LiveInput::Event(&event),
        })
        .await
    }

    async fn click(&mut self, page: &mut Page, event: &str) -> Result<String> {
        Ok(self.send(page, json!({"type":event})).await?.html)
    }

    async fn picking(&self, id: i64) -> Result<PickingList> {
        self.warehouse
            .get_picking_list(self.db, self.scope, COMPANY, id)
            .await?
            .ok_or(Error::Internal)
    }

    async fn packing(&self, id: i64) -> Result<PackingList> {
        self.warehouse
            .get_packing_list(self.db, self.scope, COMPANY, id)
            .await?
            .ok_or(Error::Internal)
    }

    async fn order(&mut self, order: i64, quantity: i32) -> Result<PickingList> {
        let event = order * 100;
        stage_confirmed_sales_order(
            self.db,
            self.scope.tenant(),
            COMPANY,
            order,
            &format!("SO-{order}"),
            event,
            "BRACKET",
            "Shelf bracket",
            Decimal::from(quantity),
        )
        .await?;
        // The same item occurs twice. Both source lines must stay distinct.
        self.db
            .get()
            .await?
            .execute(
                "INSERT INTO supply_chain_warehouse_sales_order_lines
             (tenant_id,company_id,warehouse_sales_order_id,sales_order_id,line_number,
              event_id,event_key,item_ref,description,unit,ordered_quantity)
             SELECT tenant_id,company_id,warehouse_sales_order_id,sales_order_id,2,
                    event_id+1,event_key||'-second',item_ref,description,unit,ordered_quantity
             FROM supply_chain_warehouse_sales_order_lines
             WHERE tenant_id=$1 AND company_id=$2 AND sales_order_id=$3 AND line_number=1",
                &[&self.scope.tenant(), &COMPANY, &order],
            )
            .await?;
        let lines = [1, 2]
            .into_iter()
            .map(|n| NewPickingListLine {
                source_order_line_number: Some(n),
                item_ref: "BRACKET".into(),
                description: "Shelf bracket".into(),
                unit: "pcs".into(),
                bin_code: format!("R-{n}"),
                requested_quantity: quantity.to_string(),
                ..Default::default()
            })
            .collect();
        kept(
            self.warehouse
                .create_picking_list(
                    self.db,
                    self.scope,
                    COMPANY,
                    &NewPickingList {
                        warehouse_location_code: "MAIN-WH".into(),
                        sales_order_id: Some(order),
                        lines,
                        ..Default::default()
                    },
                )
                .await?,
        )
    }

    async fn split_pick(&mut self, list: &PickingList) -> Result<Page> {
        let mut first = self.open("picking_list", list.id).await?;
        let mut other = self.open("picking_list", list.id).await?;
        let line = list.lines[1].id;
        self.click(&mut other, "open_pick").await?;
        self.send(&mut other, json!({"type":"pick_form","pick[qty_0]":"3"}))
            .await?;
        let start = self.click(&mut first, "open_pick").await?;
        assert!(start.contains("R-2") && start.contains("13 pcs to pick · 0 assigned · 13 left"));
        self.send(
            &mut first,
            json!({"type":"next_pick_field","pick[lot_1]":"CEDAR"}),
        )
        .await?;
        let added = self
            .send(
                &mut first,
                json!({"type":"next_pick_field","pick[qty_1]":"7"}),
            )
            .await?;
        assert!(added.html.contains("7 assigned · 6 left"));
        let second = self
            .send(
                &mut first,
                json!({"type":"pick_form","pick[lot_2]":"PINE","pick[qty_2]":"6"}),
            )
            .await?;
        assert!(second.html.contains("13 assigned · 0 left"));
        self.send(&mut first, json!({"type":"remove_pick_row","key":"2"}))
            .await?;
        self.send(
            &mut first,
            json!({"type":"add_pick_row","key":line.to_string()}),
        )
        .await?;
        self.send(&mut first, json!({"type":"pick_form","pick[lot_3]":"PINE"}))
            .await?;
        assert!(self
            .click(&mut first, "save_pick")
            .await?
            .contains("picking-confirm-dialog"));
        let invalid = self
            .send(
                &mut first,
                json!({"type":"pick_form","pick[qty_3]":"5.00001"}),
            )
            .await?;
        assert!(
            invalid.html.contains("decimal places") && invalid.html.contains("7 assigned · 6 left")
        );
        let over = self
            .send(&mut first, json!({"type":"pick_form","pick[qty_3]":"7"}))
            .await?;
        assert!(over.html.contains("1 over") && over.html.contains("CEDAR"));
        self.click(&mut first, "save_pick").await?;
        assert!(self.picking(list.id).await?.allocations.is_empty());
        self.send(&mut first, json!({"type":"pick_form","pick[qty_3]":"6"}))
            .await?;
        self.click(&mut first, "save_pick").await?;
        assert!(self
            .click(&mut other, "save_pick")
            .await?
            .contains("picking-confirm-dialog"));
        let after = self.picking(list.id).await?;
        assert_eq!(after.status, PickingStatus::InProgress);
        assert_eq!(after.lines[0].remaining_quantity(), Decimal::from(13));
        assert_eq!(after.allocations.len(), 2);
        assert!(after
            .allocations
            .iter()
            .all(|a| a.picking_list_line_id == line));
        Ok(first)
    }

    async fn save_draft(&mut self, page: &mut Page) -> Result<i64> {
        let body = self.send(page, json!({"type":"save_packing_list"})).await?;
        body.redirect
            .as_deref()
            .and_then(|s| s.rsplit('/').next()?.parse().ok())
            .ok_or(Error::Internal)
    }

    async fn together(&mut self, list: &PickingList, page: &mut Page) -> Result<i64> {
        self.click(page, "open_pack").await?;
        self.send(page, json!({"type":"move_item","key":"3"}))
            .await?;
        let moved = self
            .send(page, json!({"type":"choose_package","destination":"0"}))
            .await?;
        assert!(
            moved.html.contains("Package 1 · 13 pcs") && !moved.html.contains("id=\"move-item-3\"")
        );
        self.send(page, json!({"type":"package_details","key":"0"}))
            .await?;
        self.send(
            page,
            json!({"type":"pack_form","pack[0_gross_weight]":"2.75","pack[0_weight_unit]":"kg",
            "pack[0_length]":"23","pack[0_dimension_unit]":"cm","pack[0_notes]":"Keep dry"}),
        )
        .await?;
        self.send(page, json!({"type":"pack_form","pack[qty_1]":"7.5"}))
            .await?;
        let correction = self.click(page, "save_packing_list").await?;
        assert!(correction.contains("Keep dry") && correction.contains("0.5 over"));
        self.send(page, json!({"type":"pack_form","pack[qty_1]":"7"}))
            .await?;
        let id = self.save_draft(page).await?;
        let before = self.packing(id).await?;
        assert_eq!(before.packages.len(), 1);
        assert_eq!(before.packages[0].lines.len(), 2);
        assert_eq!(before.packages[0].gross_weight, Some(Decimal::new(275, 2)));
        let mut packing = self.open("packing_list", id).await?;
        let mut reviewed = self.open("packing_list", id).await?;
        self.click(&mut reviewed, "open_complete").await?;
        let mut stale = self.open("packing_list", id).await?;
        self.click(&mut stale, "open_packages").await?;
        self.click(&mut packing, "open_edit").await?;
        let saved = self
            .send(
                &mut packing,
                json!({"type":"update_packing_list","edit[ship_to]":"North dock"}),
            )
            .await?;
        assert!(
            saved.html.contains("North dock")
                && saved.html.contains("data-phone-label=\"Quantity\"")
                && saved.html.contains("data-phone-label=\"Unit\"")
        );
        self.click(&mut reviewed, "confirm_complete_packing")
            .await?;
        let after = self.packing(id).await?;
        assert_eq!(after.status, PackingStatus::Draft);
        assert_eq!(after.packages[0].notes.as_deref(), Some("Keep dry"));
        for (old, new) in before.packages[0]
            .lines
            .iter()
            .zip(&after.packages[0].lines)
        {
            assert_eq!((old.id, old.quantity), (new.id, new.quantity));
        }
        self.send(&mut stale, json!({"type":"pack_form","pack[qty_1]":"3"}))
            .await?;
        assert!(self
            .click(&mut stale, "update_packing_list")
            .await?
            .contains("create-packing-dialog"));
        assert_eq!(self.packing(id).await?.revision, after.revision);
        assert!(self
            .picking(list.id)
            .await?
            .allocations
            .iter()
            .all(|a| a.unpacked_quantity().is_zero()));
        Ok(id)
    }
}

impl Forms<'_> {
    async fn complete(&mut self, id: i64, order: i64, count: i64, total: i32) -> Result<()> {
        let mut page = self.open("packing_list", id).await?;
        let review = self.click(&mut page, "open_complete").await?;
        assert!(review.contains("complete-packing-dialog"));
        if count == 2 {
            assert!(
                review.contains("Lot CEDAR")
                    && review.contains("7 pcs")
                    && review.contains("Lot PINE")
                    && review.contains("6 pcs")
            );
            assert!(
                !review.contains("edit-packages")
                    && !review.contains("edit-packing-list")
                    && !review.contains("cancel-packing-btn")
            );
        }
        let done = self.click(&mut page, "confirm_complete_packing").await?;
        assert!(!done.contains("complete-packing-btn") && !done.contains("edit-packages"));
        self.click(&mut page, "confirm_complete_packing").await?;
        assert_eq!(self.packing(id).await?.status, PackingStatus::Packed);
        let parts = self
            .db
            .get()
            .await?
            .query_one(
                "SELECT count(*),count(DISTINCT payload->>'part_index'),
                sum((payload->'line'->>'quantity')::numeric)::integer,
                count(DISTINCT payload->'line'->>'lot_code')
             FROM base_events WHERE tenant_id=$1 AND name=$2 AND subject=$3
             AND payload->>'sales_order_id'=$4 AND payload->>'part_count'=$5
             AND payload->'line'->>'source_order_line_number'='2'",
                &[
                    &self.scope.tenant(),
                    &PACKING_COMPLETED,
                    &format!("packing_list:{id}"),
                    &order.to_string(),
                    &count.to_string(),
                ],
            )
            .await?;
        assert_eq!(parts.get::<_, i64>(0), count);
        assert_eq!(parts.get::<_, i64>(1), count);
        assert_eq!(parts.get::<_, i32>(2), total);
        assert_eq!(parts.get::<_, i64>(3), count);
        Ok(())
    }

    async fn separate(&mut self, list: &PickingList, page: &mut Page) -> Result<()> {
        self.click(page, "open_pack").await?;
        let id = self.save_draft(page).await?;
        let saved = self.packing(id).await?;
        assert_eq!(saved.packages.len(), 2);
        let allocation = saved.packages[0].lines[0].picking_allocation_id;
        let mut draft = self.open("packing_list", id).await?;
        self.click(&mut draft, "open_packages").await?;
        self.send(&mut draft, json!({"type":"pack_form","pack[qty_1]":"3.5"}))
            .await?;
        self.send(&mut draft, json!({"type":"add_lot","key":"2"}))
            .await?;
        self.send(
            &mut draft,
            json!({"type":"choose_lot","allocation":allocation.to_string()}),
        )
        .await?;
        self.click(&mut draft, "update_packing_list").await?;
        let split = self.packing(id).await?;
        assert_eq!(split.packages[1].lines.len(), 2);
        assert_eq!(split.packages[1].lines[1].quantity, Decimal::new(35, 1));
        assert!(self
            .picking(list.id)
            .await?
            .allocations
            .iter()
            .all(|a| a.unpacked_quantity().is_zero()));
        self.click(&mut draft, "open_packages").await?;
        self.send(&mut draft, json!({"type":"pack_form","pack[qty_1]":"2.5"}))
            .await?;
        self.click(&mut draft, "update_packing_list").await?;
        let revised = self.picking(list.id).await?;
        assert_eq!(revised.allocations[0].unpacked_quantity(), Decimal::ONE);
        assert!(revised.allocations[1].unpacked_quantity().is_zero());
        self.click(&mut draft, "open_cancel").await?;
        for _ in 0..2 {
            self.send(
                &mut draft,
                json!({"type":"confirm_cancel_packing","reason":"Repack"}),
            )
            .await?;
        }
        assert!(self
            .picking(list.id)
            .await?
            .allocations
            .iter()
            .all(|a| a.packed_quantity.is_zero()));
        self.click(page, "open_pick").await?;
        self.send(page,json!({"type":"pick_form","pick[qty_0]":"11",
            format!("pick[short_{}]",list.lines[0].id):"2",format!("pick[reason_{}]",list.lines[0].id):"Damaged"})).await?;
        self.click(page, "save_pick").await?;
        let closed = self.picking(list.id).await?;
        assert_eq!(closed.status, PickingStatus::Picked);
        assert_eq!(closed.lines[0].short_quantity, Decimal::from(2));
        Ok(())
    }

    async fn many_lots(&mut self) -> Result<()> {
        const LOTS: i32 = 160;
        let list = self.order(7320, LOTS).await?;
        let mut page = self.open("picking_list", list.id).await?;
        self.click(&mut page, "open_pick").await?;
        let start = std::time::Instant::now();
        for i in 1..=LOTS {
            let event = json!({"type":"next_pick_field",format!("pick[lot_{i}]"): format!("B-{i:03}"),
                format!("pick[qty_{i}]"):"1"});
            let body = self.send(&mut page, event).await?;
            if i == LOTS {
                println!(
                    "Split pick form {} bytes, entered in {:?}",
                    body.html.len(),
                    start.elapsed()
                );
                assert!(body.html.contains("160 assigned · 0 left"));
            }
        }
        self.click(&mut page, "save_pick").await?;
        assert_eq!(
            self.picking(list.id).await?.allocations.len(),
            LOTS as usize
        );
        let start = std::time::Instant::now();
        let html = self.click(&mut page, "open_pack").await?;
        println!(
            "Package form {} bytes, opened in {:?}",
            html.len(),
            start.elapsed()
        );
        let id = self.save_draft(&mut page).await?;
        self.complete(id, 7320, i64::from(LOTS), LOTS).await
    }
}

async fn packing_role(services: &Services, db: &mut Db, admin: &Scope) -> Result<(Scope, String)> {
    use bilibi_authz::{
        grants::{CreatedRole, Grants},
        roles::NewRole,
    };
    use bilibi_supply_chain_warehouse::{PACK, VIEW};
    let grants = services.get::<Grants>("base/authz.grants")?;
    let CreatedRole::Created(role) = grants
        .create_role_with_capabilities(
            db,
            admin,
            &NewRole {
                company_id: Some(COMPANY),
                name: "Packing bench".into(),
                code: "packing_bench".into(),
                description: "Review and complete packages".into(),
            },
            &[VIEW.into(), PACK.into()],
        )
        .await?
    else {
        return Err(Error::Internal);
    };
    let auth = services.get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?;
    let staff = auth
        .authenticate(&**db.get().await?, admin.tenant(), 3, "walkthrough".into())
        .await?;
    grants
        .assign_role(db, admin, staff.user(), role, true)
        .await?;
    // Start with a member who has a role but no desk.
    let accounts = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    // The job-role walkthrough may already have given this member a desk.
    if bilibi_company::work_companies(&**db.get().await?, &staff, &[VIEW])
        .await?
        .is_empty()
    {
        crate::staff_admin(db, services, &staff, "Packing operator").await?;
    }
    let login = accounts
        .login(
            db,
            "staff@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Internal)?;
    let scope = auth
        .authenticate(
            &**db.get().await?,
            admin.tenant(),
            staff.user(),
            "walkthrough".into(),
        )
        .await?;
    Ok((scope, login.token))
}

pub(super) async fn exercise(
    services: &Services,
    db: &mut Db,
    warehouse: &Warehouse,
    admin: &Scope,
    manager: &Scope,
    credential: &str,
) -> Result<()> {
    let pages = services.get::<PageService<Scope, Error>>("supply_chain/warehouse.pages")?;
    let mut forms = Forms {
        db,
        pages: &pages,
        warehouse,
        scope: manager,
        credential,
    };
    let list = forms.order(7310, 13).await?;
    let mut page = forms.split_pick(&list).await?;
    let id = forms.together(&list, &mut page).await?;
    let pdf = services.get::<bilibi_ui::download::DownloadService<Scope, Error>>(
        "supply_chain/warehouse.packing-print",
    )?;
    let document = crate::pdf_engine::printed(
        "packing list PDF",
        pdf.0
            .serve(bilibi_ui::download::DownloadRequest {
                db: forms.db,
                operation: "packing_list_pdf",
                scope: manager,
                path: &HashMap::from([("id".into(), id.to_string())]),
                query: &HashMap::new(),
            })
            .await,
    )?;
    assert!(document.bytes.starts_with(b"%PDF-"));
    let (packer, token) = packing_role(services, forms.db, admin).await?;
    Forms {
        db: forms.db,
        pages: &pages,
        warehouse,
        scope: &packer,
        credential: &token,
    }
    .complete(id, 7310, 2, 13)
    .await?;
    let second = forms.order(7311, 13).await?;
    let mut page = forms.split_pick(&second).await?;
    forms.separate(&second, &mut page).await?;
    forms.many_lots().await?;
    for order in [7330, 7331] {
        let ready = forms.order(order, 13).await?;
        println!("Ready to pick /supply-chain/picking-lists/{}", ready.id);
    }
    Ok(())
}
