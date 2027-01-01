//! A fingerprint of the rows behind the draft order form's choices: the
//! company's active suppliers and tax codes, and a supplier's price
//! agreements. A form event that leaves its company and supplier alone uses
//! it to keep the loaded choices instead of reading every list again.
use bilibi_database::Result;
use tokio_postgres::GenericClient;

/// Changes whenever one of the form's supplier, tax code or price agreement
/// choices changes for `company_id` and `supplier_id`.
pub(crate) async fn fingerprint(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    supplier_id: i64,
) -> Result<String> {
    let row = client
        .query_one(
            "SELECT concat_ws('|', \
                (SELECT COALESCE(md5(string_agg(s::text, '|' ORDER BY s.id)), '') FROM ( \
                    SELECT id, code, name, active, party_kind, party_id, company_id \
                    FROM supply_chain_purchasing_suppliers \
                    WHERE tenant_id=$1 AND company_id=$2 AND active \
                ) s), \
                (SELECT COALESCE(md5(string_agg(t::text, '|' ORDER BY t.id)), '') FROM ( \
                    SELECT id, code, name, rate, active, company_id \
                    FROM supply_chain_purchasing_tax_codes \
                    WHERE tenant_id=$1 AND company_id=$2 AND active \
                ) t), \
                (SELECT COALESCE(md5(string_agg(a::text, '|' ORDER BY a.id)), '') FROM ( \
                    SELECT id, supplier_id, external_item_ref, currency_code, min_quantity, \
                           max_quantity, unit_price, effective_on, effective_until, active, company_id \
                    FROM supply_chain_purchasing_price_agreements \
                    WHERE tenant_id=$1 AND company_id=$2 AND supplier_id=$3 \
                ) a) \
            )",
            &[&tenant, &company_id, &supplier_id],
        )
        .await?;
    Ok(row.try_get(0)?)
}
