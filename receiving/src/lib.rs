//! Receiving (`supply_chain/receiving`), ported from Bilimbi's facade.
//! One authorized facade over private SQL, validation and lifecycle rules.
//! Writes serialize on the writable company and atomically commit receipt,
//! Purchasing quantities, audit and durable domain events. See README.md.
mod agent;
mod contributions;
mod files;
mod history;
mod landed_cost;
mod lifecycle;
mod opening;
mod record_kind;
mod records;
mod types;
mod validate;
mod web;

pub use contributions::{
    CAPABILITIES, CONFIGURE, GOODS_RECEIVED, MANAGE_COSTS, MANAGE_RECEIPTS, POST_COSTS,
    POST_RECEIPTS, RECEIPT_REVERSED, RECORD_OPENING, VIEW, VIEW_COSTS,
};
pub use landed_cost::types::*;
pub use landed_cost::{LANDED_COST_POSTED, LANDED_COST_REVERSED};
pub use types::*;

use bilibi_company::WriteError;
use bilibi_currency::Currencies;
use bilibi_database::{Db, Error, MutationBoundary, MutationTransaction, Result};
use bilibi_events::Events;
use bilibi_supply_chain_purchasing::Purchasing;
use bilibi_tenancy::Scope;
use std::sync::Arc;
use tokio_postgres::{Client, GenericClient};

pub const MODULE: &str = "supply_chain/receiving";
pub const SERVICE: &str = "supply_chain/receiving.receiving";
pub const DEFAULT_LIMIT: i64 = 100;
pub const MAX_LIMIT: i64 = 500;

macro_rules! write {
    ($self:ident, $db:ident, $scope:ident, $company:ident, $cap:ident, $action:literal, |$tx:ident| $body:expr) => {{
        let client = $db.get_mut().await?;
        let Some(mut $tx) = $self.begin(client, $scope, $company, $cap, $action).await? else {
            return Ok(Outcome::CompanyArchived);
        };
        let result = $body.await;
        // Roll back errors as well as business refusals. In particular,
        // Events preflight errors need not poison a transaction themselves.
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

pub struct Receiving {
    mutations: Arc<MutationBoundary>,
    purchasing: Arc<Purchasing>,
    events: Arc<Events>,
    currencies: Arc<Currencies>,
    pub(crate) media: Arc<bilibi_media::Media>,
}
impl Receiving {
    /// Sets the decimals each landed cost and its charges are shown with.
    async fn show_units(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        costs: &mut [LandedCost],
    ) -> Result<()> {
        let mut units = std::collections::HashMap::new();
        for cost in costs.iter() {
            let charges = cost.charges.iter().map(|charge| &charge.currency_code);
            for code in charges.chain([&cost.currency_code]) {
                if !units.contains_key(code) {
                    let read =
                        landed_cost::currency_units(client, &self.currencies, scope, code).await?;
                    units.insert(code.clone(), read);
                }
            }
        }
        for cost in costs {
            cost.minor_units = units[&cost.currency_code];
            for charge in &mut cost.charges {
                charge.minor_units = units[&charge.currency_code];
            }
        }
        Ok(())
    }

    /// A landed cost write's answer, its saved cost carrying its decimals.
    async fn show_saved(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        outcome: Result<Outcome<LandedCost>>,
    ) -> Result<Outcome<LandedCost>> {
        let mut outcome = outcome?;
        if let Outcome::Saved(cost) = &mut outcome {
            self.show_units(client, scope, std::slice::from_mut(cost))
                .await?;
        }
        Ok(outcome)
    }

    /// Current append-only setting, or zero with absent setter/time.
    pub async fn get_settings(&self, db: &Db, scope: &Scope, company_id: i64) -> Result<Settings> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        records::settings(&**c, scope.tenant(), company_id).await
    }

    /// Append a tolerance version (0..100 percent, at most four places).
    pub async fn configure(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        percent: &str,
    ) -> Result<Outcome<Settings>> {
        write!(
            self,
            db,
            scope,
            company_id,
            CONFIGURE,
            "supply_chain.receiving.configure",
            |tx| lifecycle::configure(&mut tx, scope, company_id, percent)
        )
    }

    /// Newest receipt number first, lines included, history empty.
    pub async fn list_receipts(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: ReceiptQuery,
    ) -> Result<Vec<Receipt>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        limit(query.limit)?;
        if query.order_id.is_some_and(|id| id < 1) {
            return Err(Error::Invalid);
        }
        records::list(&**c, scope.tenant(), company_id, query).await
    }

    /// Receipts in each company of `companies`. An empty slice returns no
    /// rows. Company 0 is not found. Every id must be a work target where
    /// the actor holds [`VIEW`]; a missing desk or grant is
    /// `Error::Forbidden`. A current company is not required.
    pub async fn list_receipts_in(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        query: ReceiptQuery,
    ) -> Result<Vec<Receipt>> {
        limit(query.limit)?;
        if query.order_id.is_some_and(|id| id < 1) {
            return Err(Error::Invalid);
        }
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        let c = db.get().await?;
        self.purchasing
            .prove_listed(&**c, scope, companies, VIEW)
            .await?;
        records::list_in(&**c, scope.tenant(), companies, query).await
    }

    /// Receipts matching number, order number, delivery note, opening
    /// reference or (where the caller also holds Purchasing `view`) supplier
    /// name or code, one page at a time. `list_receipts` stays capped.
    /// Capability [`VIEW`].
    pub async fn browse_receipts(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        status: Option<ReceiptStatus>,
        browse: &bilibi_supply_chain_purchasing::ListBrowse,
    ) -> Result<bilibi_supply_chain_purchasing::ListPage<Receipt>> {
        let (pattern, offset, limit) = bilibi_supply_chain_purchasing::browse_bounds(browse)?;
        if companies.is_empty() {
            return Ok(bilibi_supply_chain_purchasing::ListPage {
                rows: vec![],
                total: 0,
            });
        }
        let purchasing_companies = {
            let c = db.get().await?;
            self.purchasing
                .prove_listed(&**c, scope, companies, VIEW)
                .await?;
            if pattern.is_some() {
                let held: std::collections::BTreeSet<i64> = match self
                    .purchasing
                    .companies_holding(&**c, scope, bilibi_supply_chain_purchasing::VIEW)
                    .await
                {
                    Ok(list) => list.into_iter().map(|company| company.id.get()).collect(),
                    Err(Error::Forbidden | Error::NotFound) => std::collections::BTreeSet::new(),
                    Err(error) => return Err(error),
                };
                companies
                    .iter()
                    .copied()
                    .filter(|id| held.contains(id))
                    .collect()
            } else {
                Vec::new()
            }
        };
        let supplier_ids = if !purchasing_companies.is_empty() {
            match self
                .purchasing
                .supplier_ids_matching(db, scope, &purchasing_companies, &browse.search)
                .await
            {
                Ok(ids) => ids,
                Err(Error::Forbidden | Error::NotFound) => Vec::new(),
                Err(error) => return Err(error),
            }
        } else {
            Vec::new()
        };
        let c = db.get().await?;
        let (rows, total) = records::browse(
            &**c,
            scope.tenant(),
            companies,
            status.map(ReceiptStatus::as_str),
            pattern.as_deref(),
            &supplier_ids,
            &browse.sort,
            browse.descending,
            offset,
            limit,
        )
        .await?;
        Ok(bilibi_supply_chain_purchasing::ListPage { rows, total })
    }

    /// One receipt in the tenant, authorized against the company that owns it.
    pub async fn get_receipt_in_tenant(
        &self,
        db: &Db,
        scope: &Scope,
        receipt_id: i64,
    ) -> Result<Option<Receipt>> {
        if receipt_id < 1 {
            return Err(Error::NotFound);
        }
        let c = db.get().await?;
        let Some(company) = records::company_of(&**c, scope.tenant(), receipt_id).await? else {
            return Ok(None);
        };
        authorize(&**c, scope, company, VIEW).await?;
        records::get(&**c, scope.tenant(), company, receipt_id, true).await
    }

    pub async fn get_receipt(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        receipt_id: i64,
    ) -> Result<Option<Receipt>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        records::get(&**c, scope.tenant(), company_id, receipt_id, true).await
    }

    pub async fn find_receipt_by_number(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        number: i64,
    ) -> Result<Option<Receipt>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        let row = c.query_opt("SELECT id FROM supply_chain_receiving_receipts WHERE tenant_id=$1 AND company_id=$2 AND receipt_number=$3", &[&scope.tenant(), &company_id, &number]).await?;
        match row {
            Some(row) => {
                records::get(&**c, scope.tenant(), company_id, row.try_get(0)?, true).await
            }
            None => Ok(None),
        }
    }

    pub async fn create_receipt(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewReceipt,
    ) -> Result<Outcome<Receipt>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_RECEIPTS,
            "supply_chain.receiving.receipt.create",
            |tx| lifecycle::create(self, &mut tx, scope, company_id, input)
        )
    }

    /// Record and post goods that arrived before the company started here.
    /// They count as received on the order without moving stock, so the write
    /// has its own capability. The same reference records once.
    pub async fn record_opening_receipt(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewOpeningReceipt,
    ) -> Result<Outcome<OpeningReceipt>> {
        write!(
            self,
            db,
            scope,
            company_id,
            RECORD_OPENING,
            "supply_chain.receiving.receipt.record_opening",
            |tx| opening::record(self, &mut tx, scope, company_id, input)
        )
    }

    /// [`Self::record_opening_receipt`] in the transaction of the caller, for a
    /// loader that saves its own record beside the receipt. It never commits,
    /// and the caller must roll back every refusal and error.
    pub async fn record_opening_receipt_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        input: &NewOpeningReceipt,
    ) -> Result<Outcome<OpeningReceipt>> {
        let expected = scope.mutation_context("receipt");
        let context = tx.context();
        let principal = |p: &bilibi_database::Principal| (p.kind.clone(), p.id.clone());
        if context.tenant != expected.tenant
            || principal(&context.actor) != principal(&expected.actor)
            || context.impersonator.as_ref().map(principal)
                != expected.impersonator.as_ref().map(principal)
        {
            return Err(Error::Forbidden);
        }
        authorize(tx.sql(), scope, company_id, RECORD_OPENING).await?;
        match bilibi_company::require_writable(tx.sql(), scope, company_id, true).await {
            Ok(_) => opening::record(self, tx, scope, company_id, input).await,
            Err(WriteError::Archived) => Ok(Outcome::CompanyArchived),
            Err(WriteError::NotFound) => Err(Error::NotFound),
            Err(WriteError::Access(error)) => Err(error),
            Err(_) => Err(Error::Internal),
        }
    }

    pub async fn update_receipt(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        receipt_id: i64,
        input: &ReceiptChanges,
    ) -> Result<Outcome<Receipt>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_RECEIPTS,
            "supply_chain.receiving.receipt.update",
            |tx| lifecycle::update(self, &mut tx, scope, company_id, receipt_id, input)
        )
    }

    pub async fn cancel_receipt(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        receipt_id: i64,
        reason: &str,
    ) -> Result<Outcome<Receipt>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_RECEIPTS,
            "supply_chain.receiving.receipt.cancel",
            |tx| lifecycle::cancel(&mut tx, scope, company_id, receipt_id, reason)
        )
    }

    pub async fn post_receipt(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        receipt_id: i64,
    ) -> Result<Outcome<Receipt>> {
        write!(
            self,
            db,
            scope,
            company_id,
            POST_RECEIPTS,
            "supply_chain.receiving.receipt.post",
            |tx| lifecycle::post(self, &mut tx, scope, company_id, receipt_id)
        )
    }

    pub async fn reverse_receipt(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        receipt_id: i64,
        input: &Reversal,
    ) -> Result<Outcome<Receipt>> {
        write!(
            self,
            db,
            scope,
            company_id,
            POST_RECEIPTS,
            "supply_chain.receiving.receipt.reverse",
            |tx| lifecycle::reverse(self, &mut tx, scope, company_id, receipt_id, input)
        )
    }

    /// Net posted accepted/rejected figures for current or past order lines.
    /// Each contributing receipt retains positive-direction quantities.
    pub async fn order_receipts(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        order_id: i64,
    ) -> Result<Vec<OrderLineReceipts>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        records::summaries(&**c, scope.tenant(), company_id, Some(order_id), None).await
    }

    pub async fn order_line_receipts(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        line_id: i64,
    ) -> Result<OrderLineReceipts> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        Ok(
            records::summaries(&**c, scope.tenant(), company_id, None, Some(line_id))
                .await?
                .pop()
                .unwrap_or_else(|| OrderLineReceipts::empty(line_id)),
        )
    }

    /// Cursor is the Receiving posting-history ID, not receipt/outbox ID.
    /// Opening receipts and their reversals are left out, as from the events.
    pub async fn list_postings(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: PostingQuery,
    ) -> Result<Vec<Posting>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW).await?;
        limit(query.limit)?;
        if query.after_posting_id.is_some_and(|id| id < 1) {
            return Err(Error::Invalid);
        }
        records::postings(&**c, scope.tenant(), company_id, query).await
    }

    pub async fn list_landed_costs(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: LandedCostQuery,
    ) -> Result<Vec<LandedCost>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW_COSTS).await?;
        limit(query.limit)?;
        if query.receipt_id.is_some_and(|id| id < 1) {
            return Err(Error::Invalid);
        }
        let mut listed = landed_cost::list(&**c, scope.tenant(), company_id, query).await?;
        self.show_units(&**c, scope, &mut listed).await?;
        Ok(listed)
    }

    pub async fn get_landed_cost(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        landed_cost_id: i64,
    ) -> Result<Option<LandedCost>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW_COSTS).await?;
        let mut found = landed_cost::get(&**c, scope.tenant(), company_id, landed_cost_id).await?;
        self.show_units(&**c, scope, found.as_mut_slice()).await?;
        Ok(found)
    }

    pub async fn receipt_landed_summaries(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        receipt_id: i64,
    ) -> Result<Vec<ReceiptLineLandedSummary>> {
        let c = db.get().await?;
        authorize(&**c, scope, company_id, VIEW_COSTS).await?;
        let mut summaries =
            landed_cost::receipt_line_summaries(&**c, scope.tenant(), company_id, receipt_id)
                .await?;
        for summary in &mut summaries {
            summary.minor_units =
                landed_cost::currency_units(&**c, &self.currencies, scope, &summary.currency_code)
                    .await?;
        }
        Ok(summaries)
    }

    pub async fn create_landed_cost(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &NewLandedCost,
    ) -> Result<Outcome<LandedCost>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_COSTS,
            "supply_chain.receiving.landed_cost.create",
            |tx| async {
                let outcome = landed_cost::create(self, &mut tx, scope, company_id, input).await;
                self.show_saved(tx.sql(), scope, outcome).await
            }
        )
    }

    pub async fn post_landed_cost(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        landed_cost_id: i64,
    ) -> Result<Outcome<LandedCost>> {
        write!(
            self,
            db,
            scope,
            company_id,
            POST_COSTS,
            "supply_chain.receiving.landed_cost.post",
            |tx| async {
                let outcome =
                    landed_cost::post(self, &mut tx, scope, company_id, landed_cost_id).await;
                self.show_saved(tx.sql(), scope, outcome).await
            }
        )
    }

    pub async fn cancel_landed_cost(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        landed_cost_id: i64,
        reason: &str,
    ) -> Result<Outcome<LandedCost>> {
        write!(
            self,
            db,
            scope,
            company_id,
            MANAGE_COSTS,
            "supply_chain.receiving.landed_cost.cancel",
            |tx| async {
                let outcome =
                    landed_cost::cancel(&mut tx, scope, company_id, landed_cost_id, reason).await;
                self.show_saved(tx.sql(), scope, outcome).await
            }
        )
    }

    pub async fn reverse_landed_cost(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        landed_cost_id: i64,
        input: &LandedCostReversal,
    ) -> Result<Outcome<LandedCost>> {
        write!(
            self,
            db,
            scope,
            company_id,
            POST_COSTS,
            "supply_chain.receiving.landed_cost.reverse",
            |tx| async {
                let outcome =
                    landed_cost::reverse(self, &mut tx, scope, company_id, landed_cost_id, input)
                        .await;
                self.show_saved(tx.sql(), scope, outcome).await
            }
        )
    }

    async fn begin<'a>(
        &self,
        client: &'a mut Client,
        scope: &Scope,
        company_id: i64,
        capability: &str,
        action: &str,
    ) -> Result<Option<MutationTransaction<'a>>> {
        let tx = self
            .mutations
            .begin(client, scope.mutation_context(action))
            .await?;
        authorize(tx.sql(), scope, company_id, capability).await?;
        match bilibi_company::require_writable(tx.sql(), scope, company_id, true).await {
            Ok(_) => Ok(Some(tx)),
            Err(WriteError::Archived) => {
                tx.rollback().await?;
                Ok(None)
            }
            Err(WriteError::NotFound) => Err(Error::NotFound),
            Err(WriteError::Access(e)) => Err(e),
            Err(_) => Err(Error::Internal),
        }
    }
}

/// The capability in `company_id`, audited, plus Core Company's work-target
/// proof: the company is live in the tenant, and a staff actor has a desk
/// there. A current company is not required. Company 0 is `Error::NotFound`.
pub(crate) async fn authorize(
    c: &dyn bilibi_tenancy::ProofClient,
    scope: &Scope,
    company_id: i64,
    cap: &str,
) -> Result<()> {
    if company_id < 1 {
        return Err(Error::NotFound);
    }
    bilibi_company::authorize_work_target(c, scope, company_id, cap).await?;
    Ok(())
}
fn limit(value: i64) -> Result<()> {
    if (1..=MAX_LIMIT).contains(&value) {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}
