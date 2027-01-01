//! Facade methods on `Warehouse` for outbound picking lists, packing lists,
//! confirmed sales orders and default picking location configuration.
use crate::contributions::{CONFIGURE, PACK, PICK, PICKING_MANAGE, VIEW};
use crate::{
    authorize, limit, packing_ops, packing_records, picking_ops, picking_records, ConfirmPickInput,
    ConfirmedSalesOrder, NewPackingList, NewPickingList, Outcome, PackingList, PackingListChanges,
    PackingListQuery, PickingList, PickingListChanges, PickingListQuery, Refusal, SalesOrderQuery,
    Warehouse,
};
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;

macro_rules! write_op {
    ($self:ident, $db:ident, $scope:ident, $company:ident, $cap:ident, $action:literal, |$tx:ident| $body:expr) => {{
        let client = $db.get_mut().await?;
        let Some(mut $tx) = $self.begin(client, $scope, $company, $cap, $action).await? else {
            return Ok(Outcome::CompanyArchived);
        };
        let result = $body.await;
        match result {
            Ok(Outcome::Saved(value)) => {
                $tx.commit().await?;
                Ok(Outcome::Saved(value))
            }
            Ok(other) => {
                $tx.rollback().await?;
                Ok(other)
            }
            Err(error) => {
                $tx.rollback().await?;
                Err(error)
            }
        }
    }};
}

impl Warehouse {
    pub async fn get_default_picking_location(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Option<String>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        picking_ops::read_default_picking_location(&**c, self, scope, company_id).await
    }

    pub async fn list_location_codes(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<String>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        picking_records::list_location_codes(&**c, scope.tenant(), company_id).await
    }

    pub(crate) async fn list_picking_line_options(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<(
        Vec<picking_records::KnownItemOption>,
        Vec<String>,
        Vec<picking_records::KnownBinOption>,
    )> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        picking_records::list_picking_line_options(&**c, scope.tenant(), company_id).await
    }

    pub(crate) async fn list_lot_codes(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        item_refs: &[String],
    ) -> Result<Vec<picking_records::KnownLotOption>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        picking_records::list_lot_codes(&**c, scope.tenant(), company_id, item_refs).await
    }

    pub(crate) async fn list_packing_choice_options(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<picking_records::PackingChoiceOptions> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        picking_records::list_packing_choice_options(&**c, scope.tenant(), company_id).await
    }

    pub async fn configure_default_picking_location(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        code: Option<&str>,
    ) -> Result<Outcome<Option<String>>> {
        write_op!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.warehouse.configure_default_picking_location",
            |tx| picking_ops::configure_default_picking_location(
                self, &mut tx, scope, company_id, code
            )
        )
    }

    pub async fn list_confirmed_sales_orders(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: SalesOrderQuery,
    ) -> Result<Vec<ConfirmedSalesOrder>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        limit(query.limit)?;
        self.sales_orders((&**c).into(), scope, &[company_id], None, query)
            .await
    }

    pub async fn list_confirmed_sales_orders_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: SalesOrderQuery,
    ) -> Result<Vec<ConfirmedSalesOrder>> {
        limit(query.limit)?;
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let c = db.get().await?;
        for &company in companies {
            authorize(&**c, scope, company, VIEW).await?;
        }
        self.sales_orders((&**c).into(), scope, companies, None, query)
            .await
    }

    pub(crate) async fn get_confirmed_sales_order(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        sales_order_id: i64,
    ) -> Result<Option<ConfirmedSalesOrder>> {
        if sales_order_id < 1 {
            return Ok(None);
        }
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        self.sales_order((&**c).into(), scope, company_id, sales_order_id)
            .await
    }

    pub async fn list_picking_lists(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: PickingListQuery,
    ) -> Result<Vec<PickingList>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        limit(query.limit)?;
        self.pick_lists((&**c).into(), scope, &[company_id], query)
            .await
    }

    pub async fn list_picking_lists_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: PickingListQuery,
    ) -> Result<Vec<PickingList>> {
        limit(query.limit)?;
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let c = db.get().await?;
        for &company in companies {
            authorize(&**c, scope, company, VIEW).await?;
        }
        self.pick_lists((&**c).into(), scope, companies, query)
            .await
    }

    pub async fn get_picking_list(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<Option<PickingList>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        if id < 1 {
            return Ok(None);
        }
        self.pick_sheet((&**c).into(), scope, company_id, id).await
    }

    pub async fn get_picking_list_in_tenant(
        &self,
        db: &Db,
        scope: &Scope,
        id: i64,
    ) -> Result<Option<PickingList>> {
        if id < 1 {
            return Ok(None);
        }
        let c = db.get().await?;
        let Some(row) = c
            .query_opt(
                "SELECT company_id FROM supply_chain_warehouse_picking_lists \
                 WHERE tenant_id=$1 AND id=$2",
                &[&scope.tenant(), &id],
            )
            .await?
        else {
            return Ok(None);
        };
        let company: i64 = row.try_get(0)?;
        authorize(&**c, scope, company, VIEW).await?;
        self.pick_sheet((&**c).into(), scope, company, id).await
    }

    pub async fn create_picking_list(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewPickingList,
    ) -> Result<Outcome<PickingList>> {
        write_op!(
            self,
            db,
            scope,
            company_id,
            PICKING_MANAGE,
            "supply_chain.warehouse.create_picking_list",
            |tx| picking_ops::create(self, &mut tx, scope, company_id, input)
        )
    }

    pub async fn update_picking_list(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        input: &PickingListChanges,
    ) -> Result<Outcome<PickingList>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::PickingListNotFound));
        }
        write_op!(
            self,
            db,
            scope,
            company_id,
            PICKING_MANAGE,
            "supply_chain.warehouse.update_picking_list",
            |tx| picking_ops::update(self, &mut tx, scope, company_id, id, input)
        )
    }

    pub async fn confirm_pick(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        input: &ConfirmPickInput,
    ) -> Result<Outcome<PickingList>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::PickingListNotFound));
        }
        write_op!(
            self,
            db,
            scope,
            company_id,
            PICK,
            "supply_chain.warehouse.confirm_pick",
            |tx| picking_ops::confirm_pick(self, &mut tx, scope, company_id, id, input)
        )
    }

    pub async fn cancel_picking_list(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        reason: &str,
    ) -> Result<Outcome<PickingList>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::PickingListNotFound));
        }
        write_op!(
            self,
            db,
            scope,
            company_id,
            PICKING_MANAGE,
            "supply_chain.warehouse.cancel_picking_list",
            |tx| picking_ops::cancel(&mut tx, scope, company_id, id, reason)
        )
    }

    pub async fn list_packing_lists(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: PackingListQuery,
    ) -> Result<Vec<PackingList>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        limit(query.limit)?;
        packing_records::list_in(&**c, scope.tenant(), &[company_id], query).await
    }

    pub async fn list_packing_lists_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: PackingListQuery,
    ) -> Result<Vec<PackingList>> {
        limit(query.limit)?;
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let c = db.get().await?;
        for &company in companies {
            authorize(&**c, scope, company, VIEW).await?;
        }
        packing_records::list_in(&**c, scope.tenant(), companies, query).await
    }

    /// Every packing list on one picking list, for the detail grid.
    pub(crate) async fn packing_lists_for_picking(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        picking_list_id: i64,
    ) -> Result<Vec<PackingList>> {
        if picking_list_id < 1 {
            return Ok(Vec::new());
        }
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        packing_records::list_for_picking(&**c, scope.tenant(), company_id, picking_list_id).await
    }

    pub async fn get_packing_list(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<Option<PackingList>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        if id < 1 {
            return Ok(None);
        }
        packing_records::get(&**c, scope.tenant(), company_id, id, true).await
    }

    pub async fn get_packing_list_in_tenant(
        &self,
        db: &Db,
        scope: &Scope,
        id: i64,
    ) -> Result<Option<PackingList>> {
        if id < 1 {
            return Ok(None);
        }
        let c = db.get().await?;
        let Some(row) = c
            .query_opt(
                "SELECT company_id FROM supply_chain_warehouse_packing_lists \
                 WHERE tenant_id=$1 AND id=$2",
                &[&scope.tenant(), &id],
            )
            .await?
        else {
            return Ok(None);
        };
        let company: i64 = row.try_get(0)?;
        authorize(&**c, scope, company, VIEW).await?;
        packing_records::get(&**c, scope.tenant(), company, id, true).await
    }

    pub async fn create_packing_list(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewPackingList,
    ) -> Result<Outcome<PackingList>> {
        write_op!(
            self,
            db,
            scope,
            company_id,
            PICKING_MANAGE,
            "supply_chain.warehouse.create_packing_list",
            |tx| packing_ops::create(self, &mut tx, scope, company_id, input)
        )
    }

    pub async fn update_packing_list(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        input: &PackingListChanges,
    ) -> Result<Outcome<PackingList>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::PackingListNotFound));
        }
        write_op!(
            self,
            db,
            scope,
            company_id,
            PICKING_MANAGE,
            "supply_chain.warehouse.update_packing_list",
            |tx| packing_ops::update(self, &mut tx, scope, company_id, id, input)
        )
    }

    pub async fn complete_packing_list(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<Outcome<PackingList>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::PackingListNotFound));
        }
        write_op!(
            self,
            db,
            scope,
            company_id,
            PACK,
            "supply_chain.warehouse.complete_packing_list",
            |tx| packing_ops::complete(self, &mut tx, scope, company_id, id)
        )
    }

    pub async fn cancel_packing_list(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
        reason: &str,
    ) -> Result<Outcome<PackingList>> {
        if id < 1 {
            return Ok(Outcome::Refused(Refusal::PackingListNotFound));
        }
        write_op!(
            self,
            db,
            scope,
            company_id,
            PICKING_MANAGE,
            "supply_chain.warehouse.cancel_packing_list",
            |tx| packing_ops::cancel(&mut tx, scope, company_id, id, reason)
        )
    }
}
