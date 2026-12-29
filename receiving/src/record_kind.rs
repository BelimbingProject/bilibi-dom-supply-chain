//! The receipt page and links to it use the same company access check.
use crate::VIEW;
use bilibi_database::Error;
use bilibi_grid::{Field, FieldType, GridContribution, Source, TableDecl};
use bilibi_records::{Access, RecordKind, RecordOwner};
use bilibi_tenancy::{ProofClient, ProofFuture, ReadClient, Scope};
use bilibi_ui::params::positive_id;
use std::collections::BTreeSet;

const RECEIPT_KIND: &str = "supply_chain.receiving.receipt";
const TABLE: &str = "supply_chain_receiving_receipts";

struct ReceiptOwner;

impl RecordOwner for ReceiptOwner {
    fn authorize<'a>(
        &'a self,
        client: &'a dyn ProofClient,
        scope: &'a Scope,
        id: &'a str,
    ) -> ProofFuture<'a, Access> {
        Box::pin(async move {
            let Some(id) = positive_id(Some(id)) else {
                return Ok(Access::NotFound);
            };
            let row = client
                .query_opt(
                    "SELECT company_id FROM supply_chain_receiving_receipts WHERE tenant_id=$1 AND id=$2",
                    &[&scope.tenant(), &id],
                )
                .await?;
            let Some(row) = row else {
                return Ok(Access::NotFound);
            };
            match crate::authorize(client, scope, row.try_get(0)?, VIEW).await {
                Ok(()) => Ok(Access::Readable),
                Err(Error::NotFound) => Ok(Access::NotFound),
                Err(Error::Forbidden) => Ok(Access::Forbidden),
                Err(error) => Err(error),
            }
        })
    }

    fn authorize_many<'a>(
        &'a self,
        client: &'a dyn ReadClient,
        scope: &'a Scope,
        ids: &'a [String],
    ) -> ProofFuture<'a, BTreeSet<String>> {
        Box::pin(async move {
            let ids: Vec<_> = ids.iter().filter_map(|id| positive_id(Some(id))).collect();
            if ids.is_empty() {
                return Ok(BTreeSet::new());
            }
            let companies: Vec<_> = bilibi_company::work_companies(client, scope, &[VIEW])
                .await?
                .into_iter()
                .map(|company| company.id.get())
                .collect();
            let rows = client
                .query(
                    "SELECT id::text FROM supply_chain_receiving_receipts
                     WHERE tenant_id=$1 AND id=ANY($2) AND company_id=ANY($3)",
                    &[&scope.tenant(), &ids, &companies],
                )
                .await?;
            Ok(rows.into_iter().map(|row| row.get(0)).collect())
        })
    }

    fn select_many<'a>(
        &'a self,
        client: &'a dyn ReadClient,
        scope: &'a Scope,
        ids: &'a [String],
    ) -> ProofFuture<'a, BTreeSet<String>> {
        self.authorize_many(client, scope, ids)
    }
}

bilibi_records::declare!(
    "supply_chain/receiving",
    RecordKind::new(RECEIPT_KIND, TABLE, &ReceiptOwner)
        .singular("goods receipt")
        .page("/supply-chain/receipts/{id}")
);

static GRID: GridContribution = GridContribution {
    tables: &[TableDecl::new(
        TABLE,
        "Goods receipts",
        VIEW,
        Source::company(
            "SELECT id, company_id, ('Goods receipt #' || receipt_number::text) AS label
             FROM supply_chain_receiving_receipts
             WHERE tenant_id=$1 AND company_id=$3 AND ($2::bigint=0 OR company_id IN (
                 SELECT d.company_id FROM user_desks d
                 JOIN users u ON u.tenant_id=d.tenant_id AND u.id=d.user_id
                 WHERE d.tenant_id=$1 AND u.id=$2 AND u.kind='staff' AND u.deleted_at IS NULL
             ))",
        ),
        "id",
        &[
            Field::new("id", "ID", FieldType::Integer).protected(),
            Field::new("company_id", "Company ID", FieldType::Integer).protected(),
            Field::new("label", "Goods receipt", FieldType::String).protected(),
        ],
    )
    .label_field("label")
    .record_types(&[RECEIPT_KIND])],
    record_fields: &[],
    links: &[],
};
bilibi_grid::contribute!(
    "supply_chain/receiving",
    "supply_chain/receiving.receipts",
    &GRID
);
